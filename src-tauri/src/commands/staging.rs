// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Index and commit commands: staging, selective patches, committing, discarding changes.

use super::*;
use crate::diff::IndexEntry;
use crate::engine::git_writer::{
    CommitOptions, CommitSessionContext, FixupMode, PatchDirection, SecretPolicy, ShownFindings,
};
use crate::engine::{discard, discard_lines};
use crate::ipc_error::CommandError;

#[tauri::command(async)]
pub async fn cmd_stage_file(repo_path: String, file_path: String) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        let (verdicts, _) =
            GitWriter::change_index_with(&repo_path, &[file_path], IndexAction::Stage, |argv| {
                guard_argv(&repo_path, argv).map_err(CommandError::from)
            })?;
        let policy = verdicts
            .into_iter()
            .reduce(strictest_verdict)
            .ok_or("No index commands were evaluated")?;
        Ok(Guarded { policy, output: () })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_unstage_file(
    repo_path: String,
    file_path: String,
) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        let (verdicts, _) =
            GitWriter::change_index_with(&repo_path, &[file_path], IndexAction::Unstage, |argv| {
                guard_argv(&repo_path, argv).map_err(CommandError::from)
            })?;
        let policy = verdicts
            .into_iter()
            .reduce(strictest_verdict)
            .ok_or("No index commands were evaluated")?;
        Ok(Guarded { policy, output: () })
    })
    .await
}

/// Batch stage/unstage uses the same literal-path executor as single-file actions.
#[tauri::command(async)]
pub async fn cmd_change_index(
    repo_path: String,
    file_paths: Vec<String>,
    action: IndexAction,
) -> Result<Guarded<usize>, IpcError> {
    off_thread(move || {
        let (verdicts, output) =
            GitWriter::change_index_with(&repo_path, &file_paths, action, |argv| {
                guard_argv(&repo_path, argv).map_err(CommandError::from)
            })?;
        let policy = verdicts
            .into_iter()
            .reduce(strictest_verdict)
            .ok_or("No index commands were evaluated")?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Registers an untracked file in the index with `git add -N` so individual
/// hunks can be staged selectively without staging the whole file.
#[tauri::command(async)]
pub async fn cmd_intent_to_add(
    repo_path: String,
    file_path: String,
) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        let (verdicts, _) = GitWriter::change_index_with(
            &repo_path,
            &[file_path],
            IndexAction::IntentToAdd,
            |argv| guard_argv(&repo_path, argv).map_err(CommandError::from),
        )?;
        let policy = verdicts
            .into_iter()
            .reduce(strictest_verdict)
            .ok_or("No index commands were evaluated")?;
        Ok(Guarded { policy, output: () })
    })
    .await
}

/// Sets the executable bit (`100755` / `100644`) a tracked file has in the
/// index, via `git update-index --cacheinfo`, which leaves its unstaged
/// changes unstaged.
#[tauri::command(async)]
pub async fn cmd_set_executable_mode(
    repo_path: String,
    file_path: String,
    executable: bool,
) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        let (verdicts, _) =
            GitWriter::set_executable_mode_with(&repo_path, &[file_path], executable, |argv| {
                guard_argv(&repo_path, argv).map_err(CommandError::from)
            })?;
        let policy = verdicts
            .into_iter()
            .reduce(strictest_verdict)
            .ok_or("No index commands were evaluated")?;
        Ok(Guarded { policy, output: () })
    })
    .await
}

/// Lists all tracked files currently marked `--assume-unchanged` or `--skip-worktree`.
#[tauri::command(async)]
pub async fn cmd_list_index_flagged_files(
    repo_path: String,
) -> Result<Vec<IndexFlaggedFile>, IpcError> {
    off_thread(move || GitReader::list_index_flagged_files(&repo_path)).await
}

/// Sets or clears `--assume-unchanged` or `--skip-worktree` on tracked paths.
#[tauri::command(async)]
pub async fn cmd_set_index_flag(
    repo_path: String,
    file_paths: Vec<String>,
    action: IndexFlagAction,
) -> Result<Guarded<usize>, IpcError> {
    off_thread(move || {
        let (verdicts, output) =
            GitWriter::set_index_flag_with(&repo_path, &file_paths, action, |argv| {
                guard_argv(&repo_path, argv).map_err(CommandError::from)
            })?;
        let policy = verdicts
            .into_iter()
            .reduce(strictest_verdict)
            .ok_or("No index flag commands were evaluated")?;
        Ok(Guarded { policy, output })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_stage_selective_patch(
    repo_path: String,
    file_patch: FilePatch,
    index_id: String,
) -> Result<(), IpcError> {
    off_thread(move || {
        // Paths and line contents are interpolated verbatim into the patch
        // text; validate before anything reaches `git apply`.
        PatchBuilder::validate_file_patch(&file_patch)?;
        let patch = PatchBuilder::build_selective_patch(&file_patch, true);
        let shown = IndexEntry::shown_by(&file_patch, true, &index_id);
        // This is a mutating git action (index rewrite via `git apply
        // --cached`), so it goes through the same command gate as every
        // other mutation. The argv is the one
        // GitWriter::apply_patch_to_index runs: both come from
        // apply_patch_to_index_argv. The verdict is not returned:
        // this command's IPC shape predates Guarded<()>, and changing it
        // would break the frontend contract — an allow proceeds silently, a
        // refusal surfaces as Err either way.
        guard(&repo_path, &GitWriter::apply_patch_to_index_argv())?;
        GitWriter::apply_patch_to_index(&repo_path, &patch, &shown)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_unstage_selective_patch(
    repo_path: String,
    file_patch: FilePatch,
    index_id: String,
) -> Result<(), IpcError> {
    off_thread(move || {
        PatchBuilder::validate_file_patch(&file_patch)?;
        let patch = PatchBuilder::build_selective_patch(&file_patch, false);
        let shown = IndexEntry::shown_by(&file_patch, false, &index_id);
        guard(&repo_path, &GitWriter::apply_patch_to_index_argv())?;
        GitWriter::apply_patch_to_index(&repo_path, &patch, &shown)
    })
    .await
}

/// Takes the selected hunks or lines out of the working-tree file, if its
/// content is still `worktree_id`, the one the diff shows. The output is the token that undoes it.
#[tauri::command(async)]
pub async fn cmd_discard_selective_patch(
    repo_path: String,
    file_patch: FilePatch,
    worktree_id: String,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        crate::engine::process::mark_user_action(&repo_path);
        let file_path = discard_lines::target(&file_patch)?;
        let file_policy = guard_file(&repo_path, file_path, "modify")?;
        let argv = GitWriter::apply_patch_to_worktree_argv(PatchDirection::Forward);
        let policy = strictest_verdict(file_policy, guard(&repo_path, &argv)?);
        let output = discard_lines::discard(&repo_path, &file_patch, &worktree_id)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Puts the lines of one selective discard back, if the file is still as that
/// discard left it.
#[tauri::command(async)]
pub async fn cmd_undo_selective_discard(
    repo_path: String,
    undo_token: String,
) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        crate::engine::process::mark_user_action(&repo_path);
        let entry = discard_lines::find(&repo_path, &undo_token)?;
        let file_policy = guard_file(&repo_path, entry.path(), "modify")?;
        let argv = GitWriter::apply_patch_to_worktree_argv(PatchDirection::Reverse);
        let policy = strictest_verdict(file_policy, guard(&repo_path, &argv)?);
        discard_lines::undo(&repo_path, &entry)?;
        Ok(Guarded { policy, output: () })
    })
    .await
}

/// The secret gate's policy for a commit or push the webview asked for.
/// `shown_findings` is sent only by the commit view's "Commit anyway" button
/// and the "Push anyway" / "Publish anyway" actions on a push refusal, and is
/// that refusal's own detail: what the person read before going on. It is no
/// MCP tool's argument, so an agent cannot set it.
pub(super) fn secret_policy(shown_findings: Option<ShownFindings>) -> SecretPolicy {
    shown_findings.map_or(SecretPolicy::Enforce, SecretPolicy::HumanOverride)
}

/// The configured `commit.template`, for the commit view to start a message
/// from; null when there is none. Read-only and ungated.
#[tauri::command(async)]
pub async fn cmd_commit_template(repo_path: String) -> Result<Option<String>, IpcError> {
    off_thread(move || GitReader::commit_template(&repo_path)).await
}

/// Commits the index, after the harness's command gate has judged the exact
/// command line this would run and the secret scan has read what it adds.
// One IPC parameter per option the commit view sends; grouping them would change
// the invoke shape that `check:ipc` pins.
#[allow(clippy::too_many_arguments)]
#[tauri::command(async)]
pub async fn cmd_commit(
    repo_path: String,
    message: String,
    amend: bool,
    shown_findings: Option<ShownFindings>,
    no_verify: Option<bool>,
    session_context: Option<CommitSessionContext>,
    fixup_target: Option<String>,
    fixup_mode: Option<String>,
    squash_target: Option<String>,
    signoff: Option<bool>,
    sign: Option<bool>,
) -> Result<GuardedOp<String>, IpcError> {
    off_thread(move || {
        let skip_hooks = no_verify.unwrap_or(false);
        let fixup = fixup_target.as_deref();
        let mode = FixupMode::parse(fixup_mode.as_deref())?;
        let squash = squash_target.as_deref();
        let options = CommitOptions {
            signoff: signoff.unwrap_or(false),
            sign,
        };
        let owned =
            GitWriter::commit_argv(&message, amend, skip_hooks, fixup, mode, squash, options)?;
        let argv: Vec<&str> = owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &argv)?;
        let (output, op_seq) = GitWriter::noting_op_seq(|| {
            GitWriter::commit_with_options(
                &repo_path,
                &message,
                amend,
                secret_policy(shown_findings),
                skip_hooks,
                session_context.as_ref(),
                fixup,
                mode,
                squash,
                options,
            )
        })?;
        // After the commit landed, and unable to fail it: a local caller
        // record of the type the user actually committed, when that setting
        // is on and a low-confidence draft for this repository is pending.
        crate::lappi::record_commit_outcome(&repo_path, &message);
        Ok(GuardedOp {
            policy,
            output,
            op_seq,
        })
    })
    .await
}

/// Stages every tracked change and untracked non-ignored file, then commits,
/// after the harness has judged both command lines this would run.
///
/// Interactive "quick commit" (commit-all) is one mutation, not `stageAll`
/// followed by `cmd_commit`: two lock acquisitions can absorb a concurrent
/// writer's index.
#[tauri::command(async)]
pub async fn cmd_quick_commit(
    repo_path: String,
    message: String,
    shown_findings: Option<ShownFindings>,
    no_verify: Option<bool>,
    session_context: Option<CommitSessionContext>,
    signoff: Option<bool>,
    sign: Option<bool>,
) -> Result<GuardedOp<String>, IpcError> {
    off_thread(move || {
        let skip_hooks = no_verify.unwrap_or(false);
        let options = CommitOptions {
            signoff: signoff.unwrap_or(false),
            sign,
        };
        let add_argv: Vec<&str> = std::iter::once("git")
            .chain(GitWriter::QUICK_COMMIT_ADD_ARGV.iter().copied())
            .collect();
        let add_policy = guard(&repo_path, &add_argv)?;
        let commit_owned = GitWriter::commit_argv(
            &message,
            false,
            skip_hooks,
            None,
            FixupMode::Standard,
            None,
            options,
        )?;
        let commit_argv: Vec<&str> = commit_owned.iter().map(String::as_str).collect();
        let commit_policy = guard(&repo_path, &commit_argv)?;
        let policy = strictest_verdict(add_policy, commit_policy);
        let (output, op_seq) = GitWriter::noting_op_seq(|| {
            GitWriter::quick_commit_with_options(
                &repo_path,
                &message,
                secret_policy(shown_findings),
                skip_hooks,
                session_context.as_ref(),
                options,
            )
        })?;
        crate::lappi::record_commit_outcome(&repo_path, &message);
        Ok(GuardedOp {
            policy,
            output,
            op_seq,
        })
    })
    .await
}

/// Throws away a file's working-tree changes, after the write gate has judged
/// the path. Discarding is a write to the file, and the hard rules that protect
/// credential and restricted paths apply to it exactly as they do to an edit.
#[tauri::command(async)]
pub async fn cmd_discard_changes(
    repo_path: String,
    file_path: String,
) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        crate::engine::process::mark_user_action(&repo_path);
        // A folder's name says nothing about what is in it: each file is listed
        // and judged, and they go to a stash entry instead of being removed.
        if discard::is_folder(&repo_path, &file_path)? {
            let files = discard::in_folder(&repo_path, &file_path)?;
            let (verdicts, _) = discard::discard_with(
                &repo_path,
                &files,
                |path, op| guard_file(&repo_path, path, op).map_err(CommandError::from),
                |argv| guard_argv(&repo_path, argv).map_err(CommandError::from),
            )?;
            let policy = verdicts
                .into_iter()
                .reduce(strictest_verdict)
                .ok_or("No files were evaluated")?;
            return Ok(Guarded { policy, output: () });
        }
        let op = discard_file_op(&repo_path, &file_path);
        let policy = guard_file(&repo_path, &file_path, op)?;
        GitWriter::discard_changes(&repo_path, &file_path)?;
        Ok(Guarded { policy, output: () })
    })
    .await
}

/// Lists what discarding this checkout's unstaged changes would take, for the
/// person to confirm. With `new_only`, only the files that are not in Git. With
/// `file_path`, only that path, and why when Git cannot save it first.
#[tauri::command(async)]
pub async fn cmd_preview_discard(
    repo_path: String,
    new_only: bool,
    file_path: Option<String>,
) -> Result<discard::DiscardPlan, IpcError> {
    off_thread(move || {
        crate::engine::process::mark_user_action(&repo_path);
        match file_path {
            Some(path) => discard::plan_path(&repo_path, &path),
            None => discard::plan(&repo_path, new_only),
        }
    })
    .await
}

/// Discards exactly the files the person confirmed, into one stash entry.
/// Every file and the command are judged before anything is written.
#[tauri::command(async)]
pub async fn cmd_discard_changes_batch(
    repo_path: String,
    files: Vec<discard::ShownFile>,
) -> Result<Guarded<discard::Discarded>, IpcError> {
    off_thread(move || {
        crate::engine::process::mark_user_action(&repo_path);
        let (verdicts, output) = discard::discard_with(
            &repo_path,
            &files,
            |file_path, op| guard_file(&repo_path, file_path, op).map_err(CommandError::from),
            |argv| guard_argv(&repo_path, argv).map_err(CommandError::from),
        )?;
        let policy = verdicts
            .into_iter()
            .reduce(strictest_verdict)
            .ok_or("No files were evaluated")?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Adds one rule to the `.gitignore` at the root of the checkout. The output is
/// false when the rule was already there and nothing was written.
#[tauri::command(async)]
pub async fn cmd_add_to_gitignore(
    repo_path: String,
    pattern: String,
) -> Result<Guarded<bool>, IpcError> {
    off_thread(move || {
        let op = GitWriter::gitignore_file_op(&repo_path)?;
        let policy = guard_file(&repo_path, ".gitignore", op)?;
        let output = GitWriter::add_to_gitignore(&repo_path, &pattern)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Restores a single file's working-tree content from a historical commit (or
/// its first parent when `parent` is true, to recover a file deleted in that
/// commit). Judges both the exact `git restore` command line and the target
/// file path before touching the working tree. The output is what a person
/// must confirm first (nothing was restored then), or `null` once it is done.
#[tauri::command(async)]
pub async fn cmd_restore_file_from_commit(
    repo_path: String,
    commit_id: String,
    file_path: String,
    parent: Option<bool>,
    confirmed: Option<String>,
) -> Result<Guarded<Option<crate::engine::restore_loss::RestoreLoss>>, IpcError> {
    off_thread(move || {
        let use_parent = parent.unwrap_or(false);
        let repo = validate_repo(&repo_path)?;
        let _dest = crate::engine::git_cli::sandbox_join(&repo, &file_path)?;
        let argv_owned =
            GitWriter::restore_file_from_commit_argv(&commit_id, &file_path, use_parent)?;
        let cmd_policy = guard_argv(&repo_path, &argv_owned.line())?;
        let file_policy = guard_file(&repo_path, &file_path, "modify")?;
        let policy = strictest_verdict(cmd_policy, file_policy);
        let output = GitWriter::restore_file_from_commit(
            &repo_path,
            &commit_id,
            &file_path,
            use_parent,
            confirmed.as_deref(),
        )?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// The file operation `GitWriter::discard_changes` will actually perform.
///
/// It runs `git restore` and `git clean -f` against the same path, so the act
/// depends on whether the path is in the index: a tracked file is restored, an
/// untracked one is *removed* by the clean. Declaring "modify" for both sent
/// the policy sidecar — which receives `op` in `policy.check.file` — and the
/// ledger, which records it as `file.modify`, a weaker operation than the one
/// that ran, for exactly the case where the file is destroyed.
///
/// An unreadable index fails closed to the destructive reading: a probe that
/// could not run must not produce the gentler claim.
///
/// The probe is git and runs before the gate does, so it promotes the click
/// first: shed as a deferrable read under memory pressure it would fail closed
/// to "delete" for a file that is only being restored.
pub(super) fn discard_file_op(repo_path: &str, file_path: &str) -> &'static str {
    crate::engine::process::mark_user_action(repo_path);
    match GitReader::is_tracked(repo_path, file_path) {
        Ok(true) => "modify",
        Ok(false) | Err(_) => "delete",
    }
}

/// [`GitWriter::commit_argv`], the line `GitWriter::commit_inner` runs, for a
/// commit with no sign-off or signing choice of its own.
pub(super) fn commit_amend_argv(
    message: &str,
    amend: bool,
    no_verify: bool,
    fixup_target: Option<&str>,
    squash_target: Option<&str>,
) -> Result<Vec<String>, CommandError> {
    commit_amend_argv_with_mode(
        message,
        amend,
        no_verify,
        fixup_target,
        FixupMode::Standard,
        squash_target,
    )
}

/// [`commit_amend_argv`] with an explicit [`FixupMode`] (`Standard`, `Amend`, or `Reword`).
pub(super) fn commit_amend_argv_with_mode(
    message: &str,
    amend: bool,
    no_verify: bool,
    fixup_target: Option<&str>,
    fixup_mode: FixupMode,
    squash_target: Option<&str>,
) -> Result<Vec<String>, CommandError> {
    GitWriter::commit_argv(
        message,
        amend,
        no_verify,
        fixup_target,
        fixup_mode,
        squash_target,
        CommitOptions::default(),
    )
}
