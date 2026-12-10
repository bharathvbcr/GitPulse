//! History-rewriting commands: rebase, merge, restack, stash, cherry-pick, revert, reset.

use super::*;
use crate::ipc_error::CommandError;

#[tauri::command(async)]
pub async fn cmd_rebase_interactive(
    repo_path: String,
    onto_commit: String,
    steps: Vec<RebaseStep>,
) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        // Gate the native `git rebase -i --onto <onto> <onto>` command that
        // `GitWriter::execute_rebase_sequence` runs, after mirroring its input
        // validations so invalid plans are refused before reaching the gate.
        let planned = rebase_planned_commands(&repo_path, &onto_commit, &steps)?;
        let fold = VerdictFold::default();
        for argv in &planned {
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            fold.record(guard(&repo_path, &refs)?);
        }
        GitWriter::execute_rebase_sequence(&repo_path, &onto_commit, &steps)?;
        Ok(Guarded {
            policy: fold
                .finish()
                .expect("at least one planned command is always gated"),
            output: (),
        })
    })
    .await
}

/// Requests cooperative cancellation of the interactive rebase running in
/// `repo_path`, aborting any active cherry-pick and rolling back to the
/// original branch or `HEAD`.
#[tauri::command(async)]
pub async fn cmd_cancel_rebase(repo_path: String) -> Result<bool, IpcError> {
    off_thread(move || GitWriter::cancel_rebase(&repo_path)).await
}

/// Merges `branch_name` into the checked-out branch as `mode` says
/// (default, fast-forward only, always a merge commit, or squash). The
/// writer asks the gate about each command as it is about to run it, so a
/// squash's commit is judged with the message it will carry.
#[tauri::command(async)]
pub async fn cmd_merge_branch(
    repo_path: String,
    branch_name: String,
    mode: Option<MergeMode>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let fold = VerdictFold::default();
        let output = GitWriter::merge_branch(
            &repo_path,
            &branch_name,
            mode.unwrap_or_default(),
            &mut |args| {
                let argv: Vec<&str> = std::iter::once("git").chain(args.iter().copied()).collect();
                fold.record(guard(&repo_path, &argv)?);
                Ok(())
            },
        )?;
        Ok(Guarded {
            policy: fold.finish().unwrap_or_else(no_git_verdict),
            output,
        })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_restack(
    repo_path: String,
    branch: String,
    onto: String,
    fork_point: Option<String>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        // Plan, judge, and execute under ONE mutation-lock span: the upstream
        // resolved here is frozen into both the argv the gate judges and the
        // argv GitWriter executes, so the verdict can no longer describe a
        // line that did not run (the old plan-then-lock TOCTOU).
        let repo = validate_repo(&repo_path)?;
        let repo_lock = crate::engine::git_writer::repo_mutation_lock(&repo);
        let _lock_guard = repo_lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        validate_ref_name(&branch)?;
        validate_ref_name(&onto)?;
        // A cascade supplies the parent tip it read the stack at; every other
        // caller passes none and gets the computed fork point.
        let upstream = GitWriter::prepare_restack(&repo, &branch, &onto, fork_point.as_deref())?;
        let planned = [
            "git",
            "rebase",
            "--onto",
            onto.as_str(),
            upstream.as_str(),
            branch.as_str(),
        ];
        let policy = guard(&repo_path, &planned)?;
        let output = GitWriter::execute_restack(&repo, &branch, &onto, &upstream)?;
        Ok(Guarded { policy, output })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_stash_save(
    repo_path: String,
    message: Option<String>,
    options: Option<StashSaveOptions>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let options = options.unwrap_or_default();
        let argv = options.argv(message.as_deref());
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = GitWriter::stash_save_with(&repo_path, message.as_deref(), options)?;
        Ok(Guarded { policy, output })
    })
    .await
}

// --- stash -------------------------------------------------------------

/// Lists the stash stack. Read-only and ungated.
#[tauri::command(async)]
pub async fn cmd_stash_list(
    repo_path: String,
) -> Result<crate::engine::stash::StashList, IpcError> {
    off_thread(move || crate::engine::stash::list(&repo_path)).await
}

/// Renders the diff a stash entry holds, addressed by object id.
#[tauri::command(async)]
pub async fn cmd_stash_show(repo_path: String, oid: String) -> Result<DiffPayload, IpcError> {
    off_thread(move || crate::engine::stash::show(&repo_path, &oid)).await
}

/// Applies, pops, or drops a stash entry.
///
/// `expected_oid` is what the client believed `index` held. The engine
/// re-resolves the index under the repository lock and refuses on a mismatch,
/// so a stale list can fail loudly but can never destroy an entry the user did
/// not choose — the stash stack is shared with every other worktree, client
/// and agent touching this repository.
#[tauri::command(async)]
pub async fn cmd_stash_action(
    repo_path: String,
    action: StashAction,
    index: usize,
    expected_oid: String,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let (policy, output) = crate::engine::stash::run_action_with(
            &repo_path,
            action,
            index,
            &expected_oid,
            |argv| guard(&repo_path, argv).map_err(CommandError::from),
        )?;
        Ok(Guarded { policy, output })
    })
    .await
}

// --- replaying and rewinding commits -----------------------------------

/// Replays commits onto the current branch.
///
/// A conflict parks the repository mid-cherry-pick, which `cmd_repo_operation`
/// then reports and the banner offers continue/skip/abort for. That is a
/// supported outcome, not a failure to roll back.
#[tauri::command(async)]
pub async fn cmd_cherry_pick(
    repo_path: String,
    commits: Vec<String>,
    no_commit: Option<bool>,
    mainline: Option<u32>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let no_commit = no_commit.unwrap_or(false);
        let argv = GitWriter::replay_argv("cherry-pick", &commits, no_commit, mainline);
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = GitWriter::cherry_pick(&repo_path, &commits, no_commit, mainline)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Records the inverse of the given commits as new commits.
#[tauri::command(async)]
pub async fn cmd_revert(
    repo_path: String,
    commits: Vec<String>,
    no_commit: Option<bool>,
    mainline: Option<u32>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let no_commit = no_commit.unwrap_or(false);
        let argv = GitWriter::replay_argv("revert", &commits, no_commit, mainline);
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = GitWriter::revert(&repo_path, &commits, no_commit, mainline)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Moves the current branch to `target`.
///
/// `ResetMode::Hard` destroys uncommitted work irrecoverably; the mode is an
/// enum so the rendered line the gate judges names the exact flag, and the UI
/// can require its own confirmation from `discards_working_tree`.
#[tauri::command(async)]
pub async fn cmd_reset(
    repo_path: String,
    mode: ResetMode,
    target: String,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let argv = GitWriter::reset_argv(mode, &target);
        let policy = guard(&repo_path, &argv)?;
        let output = GitWriter::reset(&repo_path, mode, &target)?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// The exact mutating command [`GitWriter::execute_rebase_sequence`] will run
/// for this rebase: native `git rebase -i --onto <onto_oid> <onto_oid>`.
///
/// Mirrors the writer's input validations so an invalid plan never reaches the
/// gate or the subprocess layer.
pub(super) fn rebase_planned_commands(
    repo_path: &str,
    onto_commit: &str,
    steps: &[RebaseStep],
) -> Result<Vec<Vec<String>>, CommandError> {
    let repo = validate_repo(repo_path)?;
    validate_oid_or_revision(onto_commit)?;
    if steps.is_empty() {
        return Err("Rebase sequence is empty".into());
    }
    let mut has_kept_commit = false;
    for step in steps {
        validate_oid_or_revision(&step.commit_id)?;
        match step.action {
            crate::engine::git_writer::RebaseActionKind::Squash if !has_kept_commit => {
                return Err(format!(
                    "Cannot 'squash' commit {} without a previous commit to combine into",
                    step.commit_id
                )
                .into());
            }
            crate::engine::git_writer::RebaseActionKind::Fixup if !has_kept_commit => {
                return Err(format!(
                    "Cannot 'fixup' commit {} without a previous commit to combine into",
                    step.commit_id
                )
                .into());
            }
            crate::engine::git_writer::RebaseActionKind::Pick
            | crate::engine::git_writer::RebaseActionKind::Reword(_) => {
                has_kept_commit = true;
            }
            _ => {}
        }
    }
    let onto_oid = git_text(
        &repo,
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{onto_commit}^{{commit}}"),
        ],
    )?
    .trim()
    .to_string();

    Ok(vec![vec![
        "git".into(),
        "rebase".into(),
        "-i".into(),
        "--onto".into(),
        onto_oid.clone(),
        onto_oid,
    ]])
}

#[tauri::command(async)]
pub async fn cmd_list_turn_checkpoints(
    repo_path: String,
    limit: Option<usize>,
    offset: Option<usize>,
) -> Result<crate::engine::turn_checkpoint::TurnCheckpointList, IpcError> {
    off_thread(move || {
        let _ = validate_repo(&repo_path)?;
        let capped = limit.unwrap_or(50).clamp(1, 200);
        crate::engine::turn_checkpoint::list_turn_checkpoints_page(
            &repo_path,
            capped,
            offset.unwrap_or(0),
        )
        .map_err(CommandError::from)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_diff_turn_checkpoint(
    repo_path: String,
    id: String,
    against: Option<String>,
) -> Result<crate::engine::turn_checkpoint::TurnCheckpointDiff, IpcError> {
    off_thread(move || {
        let _ = validate_repo(&repo_path)?;
        crate::engine::turn_checkpoint::diff_turn_checkpoint(&repo_path, &id, against.as_deref())
            .map_err(CommandError::from)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_list_turn_checkpoint_files(
    repo_path: String,
    id: String,
    against: Option<String>,
) -> Result<crate::engine::turn_checkpoint::TurnCheckpointFileList, IpcError> {
    off_thread(move || {
        let _ = validate_repo(&repo_path)?;
        crate::engine::turn_checkpoint::list_turn_checkpoint_files(
            &repo_path,
            &id,
            against.as_deref(),
        )
        .map_err(CommandError::from)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_diff_turn_checkpoint_file(
    repo_path: String,
    id: String,
    against: Option<String>,
    file_path: String,
    old_path: Option<String>,
) -> Result<crate::engine::turn_checkpoint::TurnCheckpointDiff, IpcError> {
    off_thread(move || {
        let _ = validate_repo(&repo_path)?;
        crate::engine::turn_checkpoint::diff_turn_checkpoint_file(
            &repo_path,
            &id,
            against.as_deref(),
            &file_path,
            old_path.as_deref(),
        )
        .map_err(CommandError::from)
    })
    .await
}
