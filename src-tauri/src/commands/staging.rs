// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Index and commit commands: staging, selective patches, committing, discarding changes.

use super::*;
use crate::engine::git_writer::{CommitSessionContext, SecretPolicy};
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

#[tauri::command(async)]
pub async fn cmd_stage_selective_patch(
    repo_path: String,
    file_patch: FilePatch,
) -> Result<(), IpcError> {
    off_thread(move || {
        // Paths and line contents are interpolated verbatim into the patch
        // text; validate before anything reaches `git apply`.
        PatchBuilder::validate_file_patch(&file_patch)?;
        let patch = PatchBuilder::build_selective_patch(&file_patch, true);
        // This is a mutating git action (index rewrite via `git apply
        // --cached`), so it goes through the same command gate as every
        // other mutation. The argv is the one
        // GitWriter::apply_patch_to_index runs: both come from
        // apply_patch_to_index_argv. The verdict is not returned:
        // this command's IPC shape predates Guarded<()>, and changing it
        // would break the frontend contract — an allow proceeds silently, a
        // refusal surfaces as Err either way.
        guard(&repo_path, &GitWriter::apply_patch_to_index_argv())?;
        GitWriter::apply_patch_to_index(&repo_path, &patch)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_unstage_selective_patch(
    repo_path: String,
    file_patch: FilePatch,
) -> Result<(), IpcError> {
    off_thread(move || {
        PatchBuilder::validate_file_patch(&file_patch)?;
        let patch = PatchBuilder::build_selective_patch(&file_patch, false);
        guard(&repo_path, &GitWriter::apply_patch_to_index_argv())?;
        GitWriter::apply_patch_to_index(&repo_path, &patch)
    })
    .await
}

/// The secret gate's policy for a commit or push the webview asked for.
/// `allow_secrets` is sent only by the commit view's "Commit anyway" button
/// and the "Push anyway" / "Publish anyway" actions on a push refusal, which
/// a person sees after the scan refused; it is no MCP tool's argument, so an
/// agent cannot set it.
pub(super) fn secret_policy(allow_secrets: Option<bool>) -> SecretPolicy {
    if allow_secrets == Some(true) {
        SecretPolicy::HumanOverride
    } else {
        SecretPolicy::Enforce
    }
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
    allow_secrets: Option<bool>,
    no_verify: Option<bool>,
    session_context: Option<CommitSessionContext>,
    fixup_target: Option<String>,
    squash_target: Option<String>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let skip_hooks = no_verify.unwrap_or(false);
        let fixup = fixup_target.as_deref();
        let squash = squash_target.as_deref();
        // Mirror GitWriter::commit_inner's branching exactly so the judged
        // line is the line that would run: an amend with an empty message is
        // `commit --amend --no-edit`, never a fictional `-m ''`.
        let owned = commit_amend_argv(&message, amend, skip_hooks, fixup, squash)?;
        let argv: Vec<&str> = owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &argv)?;
        let output = GitWriter::commit_with_session_and_target(
            &repo_path,
            &message,
            amend,
            secret_policy(allow_secrets),
            skip_hooks,
            session_context.as_ref(),
            fixup,
            squash,
        )?;
        // After the commit landed, and unable to fail it: a local caller
        // record of the type the user actually committed, when that setting
        // is on and a low-confidence draft for this repository is pending.
        crate::lappi::record_commit_outcome(&repo_path, &message);
        Ok(Guarded { policy, output })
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
    allow_secrets: Option<bool>,
    no_verify: Option<bool>,
    session_context: Option<CommitSessionContext>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let skip_hooks = no_verify.unwrap_or(false);
        let add_argv: Vec<&str> = std::iter::once("git")
            .chain(GitWriter::QUICK_COMMIT_ADD_ARGV.iter().copied())
            .collect();
        let add_policy = guard(&repo_path, &add_argv)?;
        let commit_owned = commit_amend_argv(&message, false, skip_hooks, None, None)?;
        let commit_argv: Vec<&str> = commit_owned.iter().map(String::as_str).collect();
        let commit_policy = guard(&repo_path, &commit_argv)?;
        let policy = strictest_verdict(add_policy, commit_policy);
        let output = GitWriter::quick_commit_with_session(
            &repo_path,
            &message,
            secret_policy(allow_secrets),
            skip_hooks,
            session_context.as_ref(),
        )?;
        crate::lappi::record_commit_outcome(&repo_path, &message);
        Ok(Guarded { policy, output })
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
        let op = discard_file_op(&repo_path, &file_path);
        let policy = guard_file(&repo_path, &file_path, op)?;
        GitWriter::discard_changes(&repo_path, &file_path)?;
        Ok(Guarded { policy, output: () })
    })
    .await
}

/// Previews which untracked files and directories `git clean -n -d` would
/// remove, without modifying the working tree or touching ignored files.
#[tauri::command(async)]
pub async fn cmd_preview_clean_untracked(repo_path: String) -> Result<Vec<String>, IpcError> {
    off_thread(move || {
        crate::engine::process::mark_user_action(&repo_path);
        GitWriter::preview_clean_untracked(&repo_path)
    })
    .await
}

/// Discards working-tree changes across multiple paths in one guarded batch.
/// Every path is judged with `discard_file_op` and `guard_file` before any
/// write runs, and the strictest verdict is returned.
#[tauri::command(async)]
pub async fn cmd_discard_changes_batch(
    repo_path: String,
    file_paths: Vec<String>,
) -> Result<Guarded<usize>, IpcError> {
    off_thread(move || {
        let (verdicts, output) =
            GitWriter::discard_changes_batch_with(&repo_path, &file_paths, |file_path| {
                let op = discard_file_op(&repo_path, file_path);
                guard_file(&repo_path, file_path, op).map_err(CommandError::from)
            })?;
        let policy = verdicts
            .into_iter()
            .reduce(strictest_verdict)
            .ok_or("No files were evaluated")?;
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
        let argv: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let cmd_policy = guard(&repo_path, &argv)?;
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

/// The commit argv [`crate::engine::git_writer::GitWriter::commit_inner`] runs
/// for `(message, amend, no_verify, fixup_target, squash_target)`. Kept in
/// lockstep with that private fn by test (`commit_amend_argv_mirrors_commit_inner`);
/// if the writer ever changes flag shape or order, both must move together.
pub(super) fn commit_amend_argv(
    message: &str,
    amend: bool,
    no_verify: bool,
    fixup_target: Option<&str>,
    squash_target: Option<&str>,
) -> Result<Vec<String>, CommandError> {
    if fixup_target.is_some() && squash_target.is_some() {
        return Err("Cannot combine --fixup and --squash".into());
    }
    if amend && (fixup_target.is_some() || squash_target.is_some()) {
        return Err("Cannot combine --amend with --fixup or --squash".into());
    }
    if let Some(target) = fixup_target {
        validate_oid_or_revision(target)?;
    }
    if let Some(target) = squash_target {
        validate_oid_or_revision(target)?;
    }

    let mut args = vec!["git".to_string(), "commit".to_string()];
    if let Some(target) = fixup_target {
        args.push(format!("--fixup={target}"));
        if !message.is_empty() {
            args.push("-m".into());
            args.push(message.to_string());
        }
    } else if let Some(target) = squash_target {
        args.push(format!("--squash={target}"));
        if message.is_empty() {
            args.push("--no-edit".into());
        } else {
            args.push("-m".into());
            args.push(message.to_string());
        }
    } else if amend && message.is_empty() {
        args.push("--amend".into());
        args.push("--no-edit".into());
    } else {
        args.push("-m".into());
        args.push(message.to_string());
        if amend {
            args.push("--amend".into());
        }
    }
    if no_verify {
        args.push("--no-verify".into());
    }
    Ok(args)
}
