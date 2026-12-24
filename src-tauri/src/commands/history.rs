// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! History-rewriting commands: rebase, merge, restack, stash, cherry-pick, revert, reset.

use super::*;
use crate::engine::stash_clear::{self, StashBackups, StashesBroughtBack, StashesCleared};
use crate::ipc_error::CommandError;

/// Lists the linear commits in `onto_commit..HEAD` in oldest-first order for
/// interactive rebase planning. Read-only and ungated; enforces the same
/// ceiling and merge-commit refusal as [`cmd_rebase_interactive`].
#[tauri::command(async)]
pub async fn cmd_list_rebase_commits(
    repo_path: String,
    onto_commit: String,
) -> Result<Vec<RebaseRangeCommit>, IpcError> {
    off_thread(move || list_rebase_commits(&repo_path, &onto_commit)).await
}

#[tauri::command(async)]
pub async fn cmd_rebase_interactive(
    repo_path: String,
    onto_commit: String,
    steps: Vec<RebaseStep>,
    update_refs: Option<bool>,
) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        let update_refs = update_refs.unwrap_or(false);
        // The gate must judge the commands that actually run, and
        // execute_rebase_sequence never runs `git rebase`: it replays the
        // steps with checkout --detach / cherry-pick / commit --amend /
        // branch -f (see GitWriter::execute_rebase_sequence). A rendered
        // `git rebase …` line is a command that does not exist; worse, `-i`
        // names an interactive session this client never opens. Derive the
        // exact planned sequence here and put every line through the gate;
        // a refusal on ANY of them refuses the whole rebase before the
        // first mutation.
        let planned = rebase_planned_commands(&repo_path, &onto_commit, &steps, update_refs)?;
        let fold = VerdictFold::default();
        for argv in &planned {
            let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
            fold.record(guard(&repo_path, &refs)?);
        }
        GitWriter::execute_rebase_sequence_with_update_refs(
            &repo_path,
            &onto_commit,
            &steps,
            update_refs,
        )?;
        Ok(Guarded {
            // Representative-verdict policy for multi-command actions: the
            // strictest pass travels with the result (Blocked can never be
            // attached — it errors out above). A single "last" verdict would
            // surface the trailing `git checkout`, hiding an earlier warning
            // or demotion on the mutating cherry-picks.
            policy: fold
                .finish()
                .expect("at least one planned command is always gated"),
            output: (),
        })
    })
    .await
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
                fold.record(guard_argv(&repo_path, args)?);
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

/// What restacking `branch` onto `onto` would do, and with `above` everything
/// stacked on it, one after the other, so that a person can be asked. Changes no
/// branch. An error says why it is refused.
#[tauri::command(async)]
pub async fn cmd_plan_restack(
    repo_path: String,
    branch: String,
    onto: String,
    fork_point: Option<String>,
    above: bool,
) -> Result<Vec<crate::engine::stack_restack::StackRestackPlan>, IpcError> {
    use crate::engine::stack_restack;
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        validate_ref_name(&branch)?;
        validate_ref_name(&onto)?;
        let cut = fork_point.as_deref();
        if above {
            let stack = super::commit_graph::stack_hierarchy_for_repo(&repo_path)?;
            return stack_restack::plan_with_above(&repo, &stack, &branch, &onto, cut);
        }
        let upstream = GitWriter::prepare_restack(&repo, &branch, &onto, cut)?;
        Ok(vec![stack_restack::plan(&repo, &branch, &onto, &upstream)?])
    })
    .await
}

/// Why nothing can be restacked here at all, or null: the Git that Waylode uses
/// is too old. For a panel to say before anybody presses a button.
#[tauri::command(async)]
pub async fn cmd_restack_unavailable(repo_path: String) -> Result<Option<String>, IpcError> {
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        Ok(GitWriter::require_replay(&repo)
            .err()
            .map(CommandError::into_message))
    })
    .await
}

/// Restacks `branch` onto `onto`, with the branches below it that belong to the
/// stack. The answer names the ones that moved and the ones left where they were.
/// `agreed` is what the person was shown by [`cmd_plan_restack`]: when anything
/// about it is different now, nothing moves.
#[tauri::command(async)]
pub async fn cmd_restack(
    repo_path: String,
    branch: String,
    onto: String,
    agreed: crate::engine::stack_restack::AgreedRestack,
    workbench: State<'_, crate::workbench::WorkbenchState>,
) -> Result<Guarded<crate::engine::stack_restack::StackRestack>, IpcError> {
    let workbench = workbench.inner().clone();
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        validate_ref_name(&branch)?;
        validate_ref_name(&onto)?;
        let upstream = GitWriter::prepare_restack(&repo, &branch, &onto, Some(&agreed.base))?;
        // Planned without the lock: `apply` checks under it that every branch is
        // still where the plan found it, and shows the gate each command it runs.
        let plan = crate::engine::stack_restack::plan(&repo, &branch, &onto, &upstream)?;
        plan.require_agreed(&agreed)?;
        let fold = VerdictFold::default();
        let checks = crate::engine::post_land_restack::Checks {
            gate: &|argv| guard_argv(&repo_path, argv).map(|verdict| fold.record(verdict)),
            worktree_free: &|path| super::restack::worktree_free(&workbench, &repo_path, path),
        };
        let output = crate::engine::stack_restack::apply(&repo_path, &repo, &plan, &checks)?;
        Ok(Guarded {
            policy: fold.finish().unwrap_or_else(no_git_verdict),
            output,
        })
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
        let policy = guard_argv(&repo_path, &argv.line())?;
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
            |argv| guard_argv(&repo_path, argv).map_err(CommandError::from),
        )?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Clears the stash list the person saw as `expected_oids`, after all of it was
/// saved under a ref.
#[tauri::command(async)]
pub async fn cmd_stash_clear(
    repo_path: String,
    expected_oids: Vec<String>,
) -> Result<Guarded<StashesCleared>, IpcError> {
    off_thread(move || {
        let (policy, output) = stash_clear::clear_with(&repo_path, &expected_oids, &mut |argv| {
            guard_argv(&repo_path, argv).map_err(CommandError::from)
        })?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// The stash lists that were cleared, each with what is missing from the list
/// now. Read-only and ungated.
#[tauri::command(async)]
pub async fn cmd_stash_backups(repo_path: String) -> Result<StashBackups, IpcError> {
    off_thread(move || stash_clear::backups(&repo_path)).await
}

/// Puts what is missing from the list back from the backup `reference`.
#[tauri::command(async)]
pub async fn cmd_stash_bring_back(
    repo_path: String,
    reference: String,
) -> Result<Guarded<StashesBroughtBack>, IpcError> {
    off_thread(move || {
        let (policy, output) = stash_clear::bring_back_with(&repo_path, &reference, &mut |argv| {
            guard_argv(&repo_path, argv).map_err(CommandError::from)
        })?;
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
    record_origin: Option<bool>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let no_commit = no_commit.unwrap_or(false);
        let record_origin = record_origin.unwrap_or(false);
        let argv = GitWriter::replay_argv("cherry-pick", &commits, no_commit, record_origin);
        let policy = guard(&repo_path, &argv)?;
        let output = GitWriter::cherry_pick(&repo_path, &commits, no_commit, record_origin)?;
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
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let no_commit = no_commit.unwrap_or(false);
        let argv = GitWriter::replay_argv("revert", &commits, no_commit, false);
        let policy = guard(&repo_path, &argv)?;
        let output = GitWriter::revert(&repo_path, &commits, no_commit)?;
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

/// The exact mutating commands [`GitWriter::execute_rebase_sequence`] will run
/// for this rebase, in execution order — derived here because engine/ cannot
/// own a shared argv builder without this file growing a second gate seam.
///
/// Mirrored decision points (keep in lockstep with the writer):
/// - validations first (onto, steps non-empty, every step oid);
/// - `checkout --detach <onto>`;
/// - per step: `cherry-pick [cid|-n cid]`, plus the amend each action makes
///   (Squash amends preserving the message via `--amend --no-edit`, Fixup the
///   same, Reword amends `-m <composed> --amend`);
/// - rollback pair that runs whenever a step fails: `cherry-pick --abort`,
///   then `checkout -f <branch|head>` — gated proactively because they are
///   part of what this invocation may execute;
/// - on a branch, the success tail: `branch -f <branch> HEAD`, then
///   `checkout <branch>` (the retry reruns the same argv).
///
/// Read-only probes (status, merge-base ancestry, symbolic-ref, log) are not
/// gated, matching the existing fetch/status precedent. A failing reword
/// composition refuses up front — strictly safer than the writer's
/// mid-sequence failure.
pub(super) fn rebase_planned_commands(
    repo_path: &str,
    onto_commit: &str,
    steps: &[RebaseStep],
    update_refs: bool,
) -> Result<Vec<Vec<String>>, CommandError> {
    let repo = validate_repo(repo_path)?;
    validate_oid_or_revision(onto_commit)?;
    if steps.is_empty() {
        return Err("Rebase sequence is empty".into());
    }
    // Mirror of the writer's own input validations, so a sequence it would
    // refuse never reaches the gate or the subprocess layer.
    if let Some(first) = steps.first() {
        if matches!(
            first.action,
            crate::engine::git_writer::RebaseActionKind::Squash
                | crate::engine::git_writer::RebaseActionKind::Fixup
        ) {
            return Err(format!(
                "Cannot '{}' commit {} without a previous commit to combine into",
                match first.action {
                    crate::engine::git_writer::RebaseActionKind::Squash => "squash",
                    _ => "fixup",
                },
                first.commit_id
            )
            .into());
        }
    }
    for step in steps {
        validate_oid_or_revision(&step.commit_id)?;
    }

    let original_head = git_text(&repo, &["rev-parse", "HEAD"])?.trim().to_string();
    // Must agree with the writer this previews: a refused read is an error,
    // never "detached".
    let original_branch = crate::engine::git_reader::head_branch(&repo)?;
    let stacked_branches = if update_refs {
        GitWriter::stacked_branches_in_rebase_range(
            &repo,
            onto_commit,
            &original_head,
            original_branch.as_deref(),
        )?
    } else {
        Vec::new()
    };

    let mut planned: Vec<Vec<String>> = vec![vec![
        "git".into(),
        "checkout".into(),
        "--detach".into(),
        onto_commit.into(),
    ]];

    for step in steps {
        match &step.action {
            crate::engine::git_writer::RebaseActionKind::Pick
            | crate::engine::git_writer::RebaseActionKind::Reword(_) => {
                planned.push(vec![
                    "git".into(),
                    "cherry-pick".into(),
                    step.commit_id.clone(),
                ]);
            }
            crate::engine::git_writer::RebaseActionKind::Squash
            | crate::engine::git_writer::RebaseActionKind::Fixup => {
                planned.push(vec![
                    "git".into(),
                    "cherry-pick".into(),
                    "-n".into(),
                    step.commit_id.clone(),
                ]);
            }
            crate::engine::git_writer::RebaseActionKind::Drop => {}
        }
        match &step.action {
            // Squash folds into the picked commit keeping its message;
            // Fixup keeps it too, discarding the folded commit's own.
            crate::engine::git_writer::RebaseActionKind::Squash
            | crate::engine::git_writer::RebaseActionKind::Fixup => {
                planned.push(commit_amend_argv("", true, false, None, None)?);
            }
            crate::engine::git_writer::RebaseActionKind::Reword(new_msg) => {
                let original = git_text(&repo, &["log", "-1", "--format=%B", &step.commit_id])?;
                let message = reworded_message(&original, new_msg);
                planned.push(commit_amend_argv(&message, true, false, None, None)?);
            }
            _ => {}
        }
    }

    // Rollback commands: executed iff some step fails. Judged regardless so a
    // posture that denies them refuses the whole rebase before HEAD moves.
    planned.push(vec!["git".into(), "cherry-pick".into(), "--abort".into()]);
    let restore_target = original_branch
        .clone()
        .unwrap_or_else(|| original_head.clone());
    planned.push(vec![
        "git".into(),
        "checkout".into(),
        "-f".into(),
        restore_target,
    ]);

    // Success tail, only when the session started on a branch.
    if let Some(branch) = original_branch {
        planned.push(vec![
            "git".into(),
            "branch".into(),
            "-f".into(),
            branch.clone(),
            "HEAD".into(),
        ]);
        for (stacked_branch, _old_oid) in &stacked_branches {
            planned.push(vec![
                "git".into(),
                "branch".into(),
                "-f".into(),
                stacked_branch.clone(),
                "HEAD".into(),
            ]);
        }
        planned.push(vec!["git".into(), "checkout".into(), branch]);
    } else {
        for (stacked_branch, _old_oid) in &stacked_branches {
            planned.push(vec![
                "git".into(),
                "branch".into(),
                "-f".into(),
                stacked_branch.clone(),
                "HEAD".into(),
            ]);
        }
    }

    Ok(planned)
}

#[tauri::command(async)]
pub async fn cmd_list_turn_checkpoints(
    repo_path: String,
    limit: Option<usize>,
) -> Result<crate::engine::turn_checkpoint::TurnCheckpointList, IpcError> {
    off_thread(move || {
        let _ = validate_repo(&repo_path)?;
        let capped = limit.unwrap_or(50).clamp(1, 200);
        crate::engine::turn_checkpoint::list_turn_checkpoints(&repo_path, capped)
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
