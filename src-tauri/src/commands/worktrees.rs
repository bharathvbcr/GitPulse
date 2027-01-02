// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Worktree lifecycle commands: list, add, remove, lock, merge teardown, routes, summaries.

use super::*;
use crate::engine::worktree::MergeTeardownError;
use crate::engine::worktree_hooks::HookCaller;
use crate::engine::worktree_move::{
    move_worktree_with, preview_repair, repair_worktrees_with, Asked, MovedByHand, NotFollowed,
    Relocation, RepairPreview,
};
use crate::harness::GateArgv;
use crate::ipc_error::CommandError;
use crate::workbench::AttemptsIn;

// ---------------------------------------------------------------------------
// Linked worktrees: how agents parallelize, so they are first-class here.
// ---------------------------------------------------------------------------

/// `depth` is what the caller reads, and absent means `listing`: one
/// `git worktree list`, every count "not scanned". Each level past it costs
/// git children per worktree — `dirty` one `git status` each, `full` adds a
/// diff of every changed worktree, divergence from main and routes — so a
/// caller asks for what it renders. The default used to be `full`, and a
/// caller that read only heads or dirty counts paid for all of it: 18
/// worktrees were 37 children per listing through an 8-a-second spawn budget.
#[tauri::command(async)]
pub async fn cmd_list_worktrees(
    repo_path: String,
    depth: Option<crate::engine::worktree::ScanDepth>,
) -> Result<Vec<WorktreeInfo>, IpcError> {
    // Past `listing` it spawns git per worktree (capped), so it belongs on
    // the blocking pool like every other reader.
    let depth = depth.unwrap_or(crate::engine::worktree::ScanDepth::Listing);
    off_thread(move || crate::engine::worktree::list_worktrees_scanned(&repo_path, depth)).await
}

/// Creates a linked worktree, after the command gate has judged the exact
/// `git worktree add` line this would run.
#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_add_worktree(
    repo_path: String,
    target_path: String,
    new_branch: Option<String>,
    start_point: Option<String>,
    detach: bool,
    cow_caches: Option<bool>,
    run_hooks: Option<bool>,
    zero_copy_devmap: Option<bool>,
    seed_devmap: Option<bool>,
    sparse_paths: Option<Vec<String>>,
    fork_from: Option<String>,
) -> Result<Guarded<crate::engine::worktree::WorktreeCreated>, IpcError> {
    off_thread(move || {
        if let Some(source_wt) = fork_from
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return fork_worktree_guarded(
                &repo_path,
                source_wt,
                target_path.trim(),
                new_branch.as_deref(),
                cow_caches.unwrap_or(false),
                run_hooks.unwrap_or(false),
                devmap_mode(zero_copy_devmap, seed_devmap),
                &guard_argv,
            );
        }
        add_worktree_guarded(
            &repo_path,
            &target_path,
            new_branch.as_deref(),
            start_point.as_deref(),
            detach,
            cow_caches.unwrap_or(false),
            run_hooks.unwrap_or(false),
            devmap_mode(zero_copy_devmap, seed_devmap),
            sparse_paths.as_deref(),
            &guard_argv,
        )
    })
    .await
}

/// The DevMap state a new worktree is asked for. The zero-copy pointer, when
/// asked for, wins; otherwise `seed_devmap` asks for a CoW-cloned store; a
/// caller that names neither gets none, as before either field existed.
fn devmap_mode(
    zero_copy_devmap: Option<bool>,
    seed_devmap: Option<bool>,
) -> crate::engine::worktree::DevmapMode {
    use crate::engine::worktree::DevmapMode;
    if zero_copy_devmap.unwrap_or(false) {
        DevmapMode::ZeroCopy
    } else if seed_devmap.unwrap_or(false) {
        DevmapMode::Copy
    } else {
        DevmapMode::None
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn add_worktree_guarded(
    repo_path: &str,
    target_path: &str,
    new_branch: Option<&str>,
    start_point: Option<&str>,
    detach: bool,
    cow_caches: bool,
    run_hooks: bool,
    devmap: crate::engine::worktree::DevmapMode,
    sparse_paths: Option<&[String]>,
    gate: WorktreeGate<'_>,
) -> Result<Guarded<crate::engine::worktree::WorktreeCreated>, CommandError> {
    // GitPulse's task-worktree container has one creator, the task
    // provisioner, which keeps it out of `git status` first.
    crate::engine::worktree::refuse_gitpulse_lane_target(target_path)?;
    let has_sparse = sparse_paths
        .unwrap_or(&[])
        .iter()
        .any(|s| !s.trim().is_empty());
    // The plain add is judged here, as one line. A sparse add is a sequence
    // (add, sparse-checkout, checkout, and an undo on failure), so the engine
    // hands each git write to the same gate as it runs; the verdict reported is
    // the first one, the add's.
    let mut policy = None;
    if !has_sparse {
        let argv_owned = crate::engine::worktree::add_worktree_argv_configured(
            target_path,
            new_branch,
            start_point,
            detach,
            false,
        );
        policy = Some(gate(repo_path, &argv_owned.line())?);
    }
    let mut judge = |args: &GateArgv<'_>| -> Result<(), CommandError> {
        let verdict = gate(repo_path, &args.as_line())?;
        policy.get_or_insert(verdict);
        Ok(())
    };
    let created = crate::engine::worktree::add_worktree_configured(
        repo_path,
        target_path,
        new_branch,
        start_point,
        detach,
        cow_caches,
        // Off unless asked for; and even then only hooks a person
        // approved for this exact file run.
        run_hooks.then_some(HookCaller::Person),
        devmap,
        sparse_paths,
        &mut judge,
    )?;
    // A seeded store is the main checkout's generation; bring it to this
    // worktree's own tree (the pointer leaves no local store to build).
    if matches!(
        created.devmap,
        crate::engine::worktree::DevmapOutcome::Provisioned { zero_copy: false }
    ) {
        crate::devmap::live::refresh_seeded_worktree(
            &created.path,
            crate::devmap::live::SeededRefresh::Background,
        );
    }
    Ok(Guarded {
        policy: policy.ok_or_else(|| {
            CommandError::plain("The worktree was created without being judged by the policy gate.")
        })?,
        output: created,
    })
}

/// Forks `source_worktree_path` at its `HEAD`, carrying uncommitted changes via
/// `stash create` + `stash apply --index` and recording its verified source
/// Claude session id (when present) for CARD 33's `--fork-session` launch.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fork_worktree_guarded(
    repo_path: &str,
    source_worktree_path: &str,
    target_path: &str,
    new_branch: Option<&str>,
    cow_caches: bool,
    run_hooks: bool,
    devmap: crate::engine::worktree::DevmapMode,
    gate: WorktreeGate<'_>,
) -> Result<Guarded<crate::engine::worktree::WorktreeCreated>, CommandError> {
    let explicit_target = target_path.trim();
    let (resolved_target, resolved_branch) = if explicit_target.is_empty() {
        let (planned_path, planned_branch) = crate::workbench::agent_worktree::plan_fork_target(
            repo_path,
            source_worktree_path,
            new_branch,
        )?;
        (planned_path, Some(planned_branch))
    } else {
        // Explicit callers cannot target the `.gitpulse/worktrees` lane container directly.
        crate::engine::worktree::refuse_gitpulse_lane_target(explicit_target)?;
        (
            explicit_target.to_string(),
            new_branch
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string),
        )
    };

    let mut policy = None;
    let mut judge = |args: &GateArgv<'_>| -> Result<(), CommandError> {
        let verdict = gate(repo_path, &args.as_line())?;
        policy.get_or_insert(verdict);
        Ok(())
    };

    let mut created = crate::engine::worktree::fork_worktree_extended(
        repo_path,
        source_worktree_path,
        &resolved_target,
        resolved_branch.as_deref(),
        cow_caches,
        run_hooks,
        HookCaller::Person,
        devmap,
        &mut judge,
    )?;

    created.source_session_id = crate::workbench::conversation::latest_claude_session_for_checkout(
        std::path::Path::new(source_worktree_path),
    );

    if matches!(
        created.devmap,
        crate::engine::worktree::DevmapOutcome::Provisioned { zero_copy: false }
    ) {
        crate::devmap::live::refresh_seeded_worktree(
            &created.path,
            crate::devmap::live::SeededRefresh::Background,
        );
    }

    Ok(Guarded {
        policy: policy.ok_or_else(|| {
            CommandError::plain(
                "The forked worktree was created without being judged by the policy gate.",
            )
        })?,
        output: created,
    })
}

/// The repository's `.gitpulse/hooks` file as the approval dialog shows it:
/// its exact text, what it would run, and whether that exact text is approved.
/// `None` when the repository has no such file. Reads only.
#[tauri::command(async)]
pub async fn cmd_preview_worktree_hooks(
    repo_path: String,
) -> Result<Option<crate::engine::worktree_hooks::WorktreeHooksPreview>, IpcError> {
    off_thread(move || {
        let repo = crate::engine::git_cli::validate_repo(&repo_path)?;
        crate::engine::preview_worktree_hooks(&repo)
    })
    .await
}

/// Records consent to run the hooks file whose text is `content` — the text
/// the person was shown. Refused if the file on disk is no longer exactly that.
#[tauri::command(async)]
pub async fn cmd_approve_worktree_hooks(
    repo_path: String,
    content: String,
) -> Result<(), IpcError> {
    off_thread(move || {
        let repo = crate::engine::git_cli::validate_repo(&repo_path)?;
        crate::engine::approve_worktree_hooks(&repo, &content)
    })
    .await
}

/// Removes a linked worktree, gated like every other destructive write.
#[tauri::command(async)]
pub async fn cmd_remove_worktree(
    repo_path: String,
    target_path: String,
    force: bool,
    workbench: State<'_, crate::workbench::WorkbenchState>,
) -> Result<Guarded<crate::engine::worktree::WorktreeRemoval>, IpcError> {
    let workbench = workbench.inner().clone();
    off_thread(move || {
        remove_worktree_guarded(&workbench, &repo_path, &target_path, force, &guard_argv)
    })
    .await
}

/// The command gate as a worktree teardown is handed it: the repository and
/// the full argv (program first). The command supplies [`guard`]; a test
/// supplies the harness gate without the user-action mark.
pub(crate) type WorktreeGate<'a> =
    &'a dyn Fn(&str, &GateArgv<'_>) -> Result<crate::harness::PolicyVerdict, String>;

/// Body of [`cmd_remove_worktree`].
pub(crate) fn remove_worktree_guarded(
    workbench: &crate::workbench::WorkbenchState,
    repo_path: &str,
    target_path: &str,
    force: bool,
    gate: WorktreeGate<'_>,
) -> Result<Guarded<crate::engine::worktree::WorktreeRemoval>, CommandError> {
    // A task run's agent, a dock tab's agent or any process may be working in
    // it; removal would pull its files out from under it.
    workbench.refuse_if_in_use(target_path)?;
    let argv_owned = crate::engine::worktree::remove_worktree_argv(target_path, force);
    let policy = gate(repo_path, &argv_owned.line())?;
    // Asked again last: a `pre_remove` hook can run for minutes in between.
    let output = crate::engine::worktree::remove_worktree_after_check(
        repo_path,
        target_path,
        force,
        HookCaller::Person,
        &mut |at| workbench.refuse_if_in_use(at).map_err(CommandError::from),
    )?;
    Ok(Guarded { policy, output })
}

#[tauri::command(async)]
pub async fn cmd_lock_worktree(
    repo_path: String,
    target_path: String,
    reason: Option<String>,
) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        let argv_owned =
            crate::engine::worktree::lock_worktree_argv(&target_path, reason.as_deref());
        let policy = guard_argv(&repo_path, &argv_owned.line())?;
        crate::engine::worktree::lock_worktree(&repo_path, &target_path, reason.as_deref())?;
        Ok(Guarded { policy, output: () })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_unlock_worktree(
    repo_path: String,
    target_path: String,
) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        let argv_owned = crate::engine::worktree::unlock_worktree_argv(&target_path);
        let policy = guard_argv(&repo_path, &argv_owned.line())?;
        crate::engine::worktree::unlock_worktree(&repo_path, &target_path)?;
        Ok(Guarded { policy, output: () })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_prune_worktree(repo_path: String) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        let argv_owned = crate::engine::worktree::prune_worktree_argv();
        let policy = guard_argv(&repo_path, &argv_owned.line())?;
        crate::engine::worktree::prune_worktree(&repo_path)?;
        Ok(Guarded { policy, output: () })
    })
    .await
}

/// Moves a linked worktree's folder, unless somebody works in it, and gives what
/// is recorded for it the new place.
#[tauri::command(async)]
pub async fn cmd_move_worktree(
    app: AppHandle,
    repo_path: String,
    source_path: String,
    destination_path: String,
    workbench: State<'_, crate::workbench::WorkbenchState>,
    terminals: State<'_, crate::terminal::TerminalSessions>,
) -> Result<Guarded<Relocation>, IpcError> {
    let workbench = workbench.inner().clone();
    let tabs = terminals.session_ledger().clone();
    off_thread(move || {
        let moved = move_worktree_guarded(
            &workbench,
            &tabs,
            &repo_path,
            &source_path,
            &destination_path,
            &guard_argv,
        )?;
        tabs.emit_view(&app);
        Ok(moved)
    })
    .await
}

/// Body of [`cmd_move_worktree`].
pub(crate) fn move_worktree_guarded(
    workbench: &crate::workbench::WorkbenchState,
    tabs: &crate::terminal::session_ledger::SessionLedger,
    repo_path: &str,
    source_path: &str,
    destination_path: &str,
    gate: WorktreeGate<'_>,
) -> Result<Guarded<Relocation>, CommandError> {
    let attempts = attempts_of_a_move(workbench, source_path)?;
    let (policy, mut output) = move_worktree_with(
        repo_path,
        source_path,
        destination_path,
        &Asked {
            in_use: &|path| {
                // Also one that is about to start there.
                workbench
                    .refuse_if_run_uses(path)
                    .map_err(|why| format!("The worktree was not moved: {why}."))?;
                workbench.refuse_if_in_use_before(path, "moving")
            },
            judge: gate,
            terminals: &|moved| {
                tabs.follow_moved_worktree(moved);
                Ok(())
            },
        },
    )?;
    output.not_followed.extend(attempts);
    Ok(Guarded { policy, output })
}

/// What a move cannot carry along: a task attempt keeps the folder it ran in.
/// The worktree that was made for an attempt is not moved at all, because its
/// card finds the folder by its name.
fn attempts_of_a_move(
    workbench: &crate::workbench::WorkbenchState,
    source_path: &str,
) -> Result<Option<NotFollowed>, CommandError> {
    let note = |why: String| {
        Some(NotFollowed {
            what: "task attempts".to_owned(),
            why,
        })
    };
    match workbench.attempts_in(source_path) {
        Ok(AttemptsIn::None) => Ok(None),
        Ok(AttemptsIn::Ran(ran)) => Ok(note(format!(
            "{ran} task {} in this worktree and still {} the old folder",
            if ran == 1 {
                "attempt ran"
            } else {
                "attempts ran"
            },
            if ran == 1 { "names" } else { "name" },
        ))),
        Ok(AttemptsIn::MadeFor(title)) => Err(format!(
            "This worktree was made for an attempt at the task \"{title}\", and its card finds it \
             only in this folder, so it was not moved. Merge it or remove it from the card."
        )
        .into()),
        Err(why) if in_the_attempts_folder(source_path) => Err(format!(
            "Could not find out whether this worktree belongs to a task attempt, so it was not \
             moved: {why}"
        )
        .into()),
        Err(why) => Ok(note(format!(
            "could not find out whether any ran in this worktree: {why}"
        ))),
    }
}

/// Whether `path` is where the worktrees of task attempts are made.
fn in_the_attempts_folder(path: &str) -> bool {
    let mut above = std::path::Path::new(path)
        .ancestors()
        .skip(1)
        .map(|folder| folder.file_name().and_then(|name| name.to_str()));
    above.next().flatten() == Some("worktrees") && above.next().flatten() == Some(".gitpulse")
}

/// What a repair would write besides the links that are wrong, so that it can be
/// said before. Reads only.
#[tauri::command(async)]
pub async fn cmd_worktree_repair_preview(repo_path: String) -> Result<RepairPreview, IpcError> {
    off_thread(move || preview_repair(&repo_path)).await
}

/// Repairs the links between the repository and its worktrees. `moved` names one
/// whose folder was moved by hand, `gets_git_file` what
/// [`cmd_worktree_repair_preview`] listed.
#[tauri::command(async)]
pub async fn cmd_repair_worktree(
    app: AppHandle,
    repo_path: String,
    moved: Option<MovedByHand>,
    gets_git_file: Vec<String>,
    terminals: State<'_, crate::terminal::TerminalSessions>,
) -> Result<Guarded<Relocation>, IpcError> {
    let tabs = terminals.session_ledger().clone();
    off_thread(move || {
        let repaired = repair_worktree_guarded(
            &tabs,
            &repo_path,
            moved.as_ref(),
            &gets_git_file,
            &guard_argv,
        )?;
        tabs.emit_view(&app);
        Ok(repaired)
    })
    .await
}

/// Body of [`cmd_repair_worktree`].
pub(crate) fn repair_worktree_guarded(
    tabs: &crate::terminal::session_ledger::SessionLedger,
    repo_path: &str,
    moved: Option<&MovedByHand>,
    gets_git_file: &[String],
    gate: WorktreeGate<'_>,
) -> Result<Guarded<Relocation>, CommandError> {
    let (policy, output) = repair_worktrees_with(
        repo_path,
        moved,
        gets_git_file,
        &Asked {
            in_use: &|_| Ok(()),
            judge: gate,
            terminals: &|moved| {
                tabs.follow_moved_worktree(moved);
                Ok(())
            },
        },
    )?;
    Ok(Guarded { policy, output })
}

/// Merges a worktree branch into target_branch (defaulting to main), tears down
/// the worktree cleanly, and prunes the merged branch.
///
/// `expected_tip` is the branch commit the caller verified: when it is given
/// and the branch is anywhere else once the merge holds its lock, nothing is
/// merged. The error is the typed [`MergeTeardownError`] (`{code, message,
/// ...}`), so a caller can tell a conflict from a refusal.
///
/// `require_write_tree`: the wave sets this. Absent or false keeps the
/// in-checkout fallback when this git cannot write a merge tree. When the
/// wave sets it, `task_id` is the card whose candidate is verified before
/// the target ref moves. The panel omits both.
#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_worktree_merge_teardown(
    repo_path: String,
    worktree_path: String,
    target_branch: Option<String>,
    squash: Option<bool>,
    expected_tip: Option<String>,
    require_write_tree: Option<bool>,
    task_id: Option<String>,
    workbench: State<'_, crate::workbench::WorkbenchState>,
) -> Result<Guarded<crate::engine::worktree::MergeTeardownResult>, MergeTeardownError> {
    let workbench = workbench.inner().clone();
    // The pool carries `String` errors; the typed one rides inside the `Ok`.
    off_thread(move || {
        Ok(merge_teardown_guarded(
            &workbench,
            &repo_path,
            &worktree_path,
            target_branch.as_deref(),
            squash.unwrap_or(false),
            expected_tip.as_deref(),
            require_write_tree.unwrap_or(false),
            task_id.as_deref(),
            &guard_argv,
        ))
    })
    .await
    .map_err(|e| e.message)?
}

/// The verdict of a step that the gate did not let run, for a result that is still given. The
/// gate hands back only a text. Where that is no refusal, no rule fired and nothing was blocked:
/// the step could not be judged.
fn stopped_step_verdict(args: &GateArgv<'_>, why: &str) -> crate::harness::PolicyVerdict {
    use crate::harness::{PolicyStatus, PolicyVerdict};
    let asked = PolicyVerdict {
        target: args.full().join(" "),
        ..no_git_verdict()
    };
    if PolicyVerdict::is_refusal(why) {
        PolicyVerdict {
            status: PolicyStatus::Blocked,
            rule: "Refused".to_string(),
            reason: why.to_string(),
            detail: "the policy gate refused this step, so it did not run".to_string(),
            detail_code: "step_refused".to_string(),
            ..asked
        }
    } else {
        PolicyVerdict {
            detail: why.to_string(),
            detail_code: "step_not_judged".to_string(),
            ..asked
        }
    }
}

/// Body of [`cmd_worktree_merge_teardown`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn merge_teardown_guarded(
    workbench: &crate::workbench::WorkbenchState,
    repo_path: &str,
    worktree_path: &str,
    target_branch: Option<&str>,
    is_squash: bool,
    expected_tip: Option<&str>,
    require_write_tree: bool,
    task_id: Option<&str>,
    judge: WorktreeGate<'_>,
) -> Result<Guarded<crate::engine::worktree::MergeTeardownResult>, MergeTeardownError> {
    // Before the merge, not only before the removal: merging a branch an
    // agent is still committing to takes half its work.
    workbench.refuse_if_in_use(worktree_path)?;
    // Each step is judged as it runs, with what runs (see the engine's
    // doc). The verdict reported is the merge's: the first mutation, and
    // the one the rest depend on.
    let mut policy = None;
    let mut stopped = None;
    let lane = std::fs::canonicalize(worktree_path).ok();
    let mut gate = |args: &GateArgv<'_>| -> Result<(), CommandError> {
        let verdict = match judge(repo_path, args) {
            Ok(verdict) => verdict,
            Err(why) => {
                stopped.get_or_insert_with(|| stopped_step_verdict(args, &why));
                return Err(why.into());
            }
        };
        policy.get_or_insert(verdict);
        // Asked again right before the lane goes: a check of the merge can run for
        // many minutes, and somebody may have started to work there meanwhile.
        if args.starts_with(&["worktree", "remove"])
            && lane.is_some()
            && args.last().and_then(|at| std::fs::canonicalize(at).ok()) == lane
        {
            // A `git status` of an editor or of Waylode itself is over in a moment.
            let mut used = workbench.refuse_if_in_use(worktree_path);
            for _ in 0..10 {
                if used.is_ok() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
                used = workbench.refuse_if_in_use(worktree_path);
            }
            used?;
        }
        Ok(())
    };
    let result = if require_write_tree {
        let task = task_id.unwrap_or("").to_string();
        let host = workbench.clone();
        let mut verify = move |scratch: &std::path::Path, candidate: &str| {
            crate::workbench::verification_driver::judge_candidate(
                &host,
                &task,
                scratch,
                candidate,
                &mut std::thread::sleep,
            )
        };
        crate::engine::worktree::merge_and_teardown_verified(
            repo_path,
            worktree_path,
            target_branch,
            is_squash,
            expected_tip,
            HookCaller::Person,
            true,
            Some(&mut verify),
            &mut gate,
        )?
    } else {
        crate::engine::worktree::merge_and_teardown_requiring(
            repo_path,
            worktree_path,
            target_branch,
            is_squash,
            expected_tip,
            HookCaller::Person,
            false,
            &mut gate,
        )?
    };
    let policy = match policy {
        Some(verdict) => verdict,
        // Merged before, and the lane stays for the reason in the result: the gate
        // refused its removal, or was asked about nothing because nothing was to run.
        None if result.already_landed => stopped.unwrap_or_else(no_git_verdict),
        None => {
            return Err(MergeTeardownError::from(
                "The merge ran without being judged by the policy gate.".to_string(),
            ))
        }
    };
    Ok(Guarded {
        policy,
        output: result,
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeMergeBatchLane {
    pub worktree_path: Option<String>,
    pub branch: String,
    pub source_oid: Option<String>,
    pub squash: Option<bool>,
    pub commit_message: Option<String>,
    pub hot_files: Option<Vec<String>>,
    pub verify_in_scratch: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeMergeBatchOutcome {
    pub branch: String,
    pub worktree_path: Option<String>,
    pub ok: bool,
    pub already_landed: bool,
    pub source_oid: Option<String>,
    pub landed_oid: Option<String>,
    pub before_oid: Option<String>,
    pub batch_tip: Option<String>,
    pub checkout_advanced: bool,
    pub checkout_note: Option<String>,
    pub green_ref_note: Option<String>,
    /// Set when the landing ran no verification and would be refused once
    /// landing fails closed (phase A: recorded, nothing refused yet).
    #[serde(default)]
    pub would_refuse: Option<String>,
    /// Set when the secret scan did not read everything the lane added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_note: Option<String>,
    pub worktree_removed: bool,
    pub removal_error: Option<String>,
    pub branch_deleted: bool,
    pub branch_error: Option<String>,
    pub error_code: Option<String>,
    pub error: Option<String>,
    pub conflict_paths: Vec<String>,
    pub held_reason: Option<crate::engine::merge_tree::HeldReason>,
    /// 0-based `CompatibleBatch` index assigned by the DevMap merge-queue planner, if applied.
    #[serde(default)]
    pub plan_batch_index: Option<usize>,
    /// Reason merge-queue planning degraded to FIFO ordering for this lane, if any.
    #[serde(default)]
    pub plan_degraded_reason: Option<String>,
    /// Parked ODB conflict proposal ref (`refs/gitpulse/proposals/...`) created when this
    /// lane conflicted or failed auto-resolve, if any.
    #[serde(default)]
    pub proposal_ref: Option<String>,
    /// The lane's conflicted files that were settled by rule, which nobody has read.
    #[serde(default)]
    pub auto_resolved: Vec<crate::engine::conflict_service::AutoResolvedFile>,
    /// Number of speculative merge-train hits reused for this lane's batch.
    #[serde(default)]
    pub speculative_train_hits: usize,
    /// Number of speculative merge-train invalidations incurred before landing.
    #[serde(default)]
    pub train_invalidations: usize,
    /// Number of binary bisection splits performed before this lane resolved.
    #[serde(default)]
    pub bisection_steps: usize,
    /// Binary bisection depth at which this lane was isolated/landed.
    #[serde(default)]
    pub bisection_depth: usize,
    /// Number of scratch verification runs skipped due to a scoped tree cache hit.
    #[serde(default)]
    pub tree_verify_cache_hits: usize,
    /// Number of CAS publication attempts made for this lane's batch.
    #[serde(default)]
    pub cas_attempts: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeMergeBatchResult {
    pub target_branch: String,
    pub before_oid: Option<String>,
    pub after_oid: Option<String>,
    pub policy: crate::harness::PolicyVerdict,
    /// `true` when the DevMap merge-queue planner ordered this batch.
    #[serde(default)]
    pub plan_applied: bool,
    /// Reason merge-queue planning degraded to FIFO ordering for this batch, if any.
    #[serde(default)]
    pub plan_degraded_reason: Option<String>,
    /// Active speculative merge-train depth used for this batch (`1` when disabled or clamped).
    #[serde(default)]
    pub effective_speculative_depth: usize,
    /// Non-empty reason when host load governor or `LOW_DISK_FLOOR` clamped speculative depth to `1`.
    #[serde(default)]
    pub governor_clamp_reason: Option<String>,
    /// Effective post-land restack mode (`"off"`, `"suggest"`, or `"auto"`).
    #[serde(default)]
    pub post_land_restack_mode: String,
    /// What became of each branch stacked on a landed one, nearest first.
    #[serde(default)]
    pub restack_steps: Vec<crate::engine::post_land_restack::PostLandRestackStep>,
    /// The restack that can be undone, when branches were rewritten.
    #[serde(default)]
    pub restack_id: Option<String>,
    /// Why nothing, or less than was asked for, was restacked.
    #[serde(default)]
    pub restack_note: Option<String>,
    pub outcomes: Vec<WorktreeMergeBatchOutcome>,
}

fn land_error_parts(
    err: crate::engine::land_queue::LandError,
) -> (
    &'static str,
    String,
    Vec<String>,
    Option<crate::engine::merge_tree::HeldReason>,
) {
    use crate::engine::land_queue::LandError;
    match err {
        LandError::Conflict { message, paths, .. } => ("conflict", message, paths, None),
        LandError::PermissionDenied { message } => ("permission_denied", message, Vec::new(), None),
        LandError::InvalidArgument { message } => ("invalid_argument", message, Vec::new(), None),
        LandError::Held {
            reason, message, ..
        } => ("held", message, Vec::new(), Some(reason)),
        LandError::CommitHooks { hooks } => (
            "commit_hooks",
            format!("active commit hooks blocked landing: {}", hooks.join(", ")),
            Vec::new(),
            Some(crate::engine::merge_tree::HeldReason::CommitHooks),
        ),
        LandError::Rejected { message } => ("rejected", message, Vec::new(), None),
        LandError::CasExhausted { message } => ("cas_exhausted", message, Vec::new(), None),
        LandError::Canceled => (
            "canceled",
            "land request canceled".to_string(),
            Vec::new(),
            None,
        ),
        LandError::Failed { message } => ("failed", message, Vec::new(), None),
    }
}

fn failed_batch_outcome(
    lane: &WorktreeMergeBatchLane,
    before_oid: Option<&str>,
    source_oid: Option<String>,
    code: &str,
    message: String,
    conflict_paths: Vec<String>,
    held_reason: Option<crate::engine::merge_tree::HeldReason>,
) -> WorktreeMergeBatchOutcome {
    WorktreeMergeBatchOutcome {
        branch: lane.branch.clone(),
        worktree_path: lane.worktree_path.clone(),
        ok: false,
        already_landed: false,
        source_oid,
        landed_oid: None,
        before_oid: before_oid.map(str::to_string),
        batch_tip: None,
        checkout_advanced: false,
        checkout_note: None,
        green_ref_note: None,
        would_refuse: None,
        scan_note: None,
        worktree_removed: false,
        removal_error: None,
        branch_deleted: false,
        branch_error: None,
        error_code: Some(code.to_string()),
        error: Some(message),
        conflict_paths,
        held_reason,
        plan_batch_index: None,
        plan_degraded_reason: None,
        proposal_ref: None,
        auto_resolved: Vec::new(),
        speculative_train_hits: 0,
        train_invalidations: 0,
        bisection_steps: 0,
        bisection_depth: 0,
        tree_verify_cache_hits: 0,
        cas_attempts: 0,
    }
}

/// Returns a read-only snapshot of active speculative merge-train state,
/// telemetry counters, governor clamp status, and post-land restack mode for
/// `repo_path`.
#[tauri::command(async)]
pub async fn cmd_land_queue_status(
    repo_path: String,
    target_branch: Option<String>,
) -> Result<crate::engine::land_queue::LandQueueStatusSnapshot, IpcError> {
    off_thread(move || {
        let repo = crate::engine::validate_repo(&repo_path)?;
        Ok(crate::engine::land_queue::global_land_queue()
            .status_snapshot(&repo, target_branch.as_deref()))
    })
    .await
}

/// Computes a read-only merge-queue plan (compatible batches, recommended merge
/// order, and any DevMap degradation reason) for candidate lane targets without
/// mutating repository refs.
#[tauri::command(async)]
pub async fn cmd_worktree_merge_queue_plan(
    repo_path: String,
    target_branch: Option<String>,
    targets: Vec<String>,
    budget_ms: Option<u64>,
) -> Result<devmap_query::MergeQueuePlanReport, IpcError> {
    off_thread(move || {
        crate::engine::land_queue::plan_merge_queue_report(
            &repo_path,
            target_branch.as_deref(),
            &targets,
            Vec::new(),
            budget_ms,
        )
    })
    .await
}

/// Submits a batch of lane merges for a single target branch through
/// [`crate::engine::land_queue::global_land_queue`], isolating per-lane failures,
/// handling the branches stacked on them as the person's settings say, and
/// optionally tearing down cleanly landed worktrees.
#[tauri::command(async)]
pub async fn cmd_worktree_merge_batch(
    repo_path: String,
    target_branch: Option<String>,
    lanes: Vec<WorktreeMergeBatchLane>,
    remove_worktrees: Option<bool>,
    window: tauri::WebviewWindow,
    workbench: State<'_, crate::workbench::WorkbenchState>,
) -> Result<WorktreeMergeBatchResult, IpcError> {
    let workbench = workbench.inner().clone();
    let from_main_window = window.label() == "main";
    off_thread(move || {
        let restack = || {
            personal_restack_mode(&repo_path).map(|mode| restack_mode_for(from_main_window, mode))
        };
        worktree_merge_batch_guarded_with_mode(
            &workbench,
            &repo_path,
            target_branch.as_deref(),
            &lanes,
            remove_worktrees.unwrap_or(false),
            &restack,
            &guard_argv,
        )
    })
    .await
}

/// A landing somebody asked for in the app's own window: the git commands it
/// leads to are Waylode's own.
pub(crate) fn land_request_from_window(
    repo: &std::path::Path,
    branch: &str,
    target: &str,
    commit_oid: &str,
) -> crate::engine::land_queue::LandRequest {
    crate::engine::land_queue::LandRequest {
        route: super::policy::app_route(),
        ..crate::engine::land_queue::LandRequest::new(repo, branch, target, commit_oid)
    }
}

/// What the person's own settings, and nothing a caller says, allow to happen to
/// the branches stacked on a landed one.
fn personal_restack_mode(
    repo_path: &str,
) -> Result<crate::engine::land_queue::PostLandRestackMode, CommandError> {
    let repo = crate::engine::validate_repo(repo_path)?;
    Ok(crate::engine::land_queue::global_land_queue().resolve_post_land_restack_mode(&repo))
}

/// A popout can land, too, but it has neither the list of what was restacked nor its
/// undo. So a landing from there only suggests.
fn restack_mode_for(
    from_main_window: bool,
    mode: crate::engine::land_queue::PostLandRestackMode,
) -> crate::engine::land_queue::PostLandRestackMode {
    if from_main_window {
        mode
    } else {
        mode.min(crate::engine::land_queue::PostLandRestackMode::Suggest)
    }
}

#[cfg(test)]
pub(crate) fn worktree_merge_batch_guarded(
    workbench: &crate::workbench::WorkbenchState,
    repo_path: &str,
    target_branch: Option<&str>,
    lanes: &[WorktreeMergeBatchLane],
    remove_worktrees: bool,
    judge: WorktreeGate<'_>,
) -> Result<WorktreeMergeBatchResult, CommandError> {
    worktree_merge_batch_guarded_with_mode(
        workbench,
        repo_path,
        target_branch,
        lanes,
        remove_worktrees,
        &|| personal_restack_mode(repo_path),
        judge,
    )
}

pub(crate) fn worktree_merge_batch_guarded_with_mode(
    workbench: &crate::workbench::WorkbenchState,
    repo_path: &str,
    target_branch: Option<&str>,
    lanes: &[WorktreeMergeBatchLane],
    remove_worktrees: bool,
    restack_mode_now: &dyn Fn() -> Result<
        crate::engine::land_queue::PostLandRestackMode,
        CommandError,
    >,
    judge: WorktreeGate<'_>,
) -> Result<WorktreeMergeBatchResult, CommandError> {
    if lanes.is_empty() {
        return Err("At least one lane is required for batch merge".into());
    }
    let repo = crate::engine::validate_repo(repo_path)?;
    let target = match target_branch.map(str::trim).filter(|s| !s.is_empty()) {
        Some(name) => {
            validate_ref_name(name)?;
            name.to_string()
        }
        None => crate::engine::git_reader::compute_default_base(&repo)
            .checked()
            .ok()
            .and_then(|d| d.base.map(|(n, _)| n))
            .unwrap_or_else(|| "main".to_string()),
    };

    let target_ref = format!("refs/heads/{target}");
    let before_oid = git_text(&repo, &["rev-parse", "--verify", &target_ref])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let fold = VerdictFold::default();
    let mut outcomes: Vec<Option<WorktreeMergeBatchOutcome>> = vec![None; lanes.len()];
    let mut queued_indices = Vec::new();
    let mut requests = Vec::new();

    for (idx, lane) in lanes.iter().enumerate() {
        let branch = lane.branch.trim();
        if branch.is_empty() || validate_ref_name(branch).is_err() {
            outcomes[idx] = Some(failed_batch_outcome(
                lane,
                before_oid.as_deref(),
                lane.source_oid.clone(),
                "invalid_argument",
                format!("Invalid branch name {:?}", lane.branch),
                Vec::new(),
                None,
            ));
            continue;
        }
        if branch == target {
            outcomes[idx] = Some(failed_batch_outcome(
                lane,
                before_oid.as_deref(),
                lane.source_oid.clone(),
                "invalid_argument",
                format!("Cannot merge branch {branch:?} into itself"),
                Vec::new(),
                None,
            ));
            continue;
        }
        if let Some(wt_path) = lane
            .worktree_path
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Err(err) = workbench.refuse_if_in_use(wt_path) {
                outcomes[idx] = Some(failed_batch_outcome(
                    lane,
                    before_oid.as_deref(),
                    lane.source_oid.clone(),
                    "refused",
                    err,
                    Vec::new(),
                    None,
                ));
                continue;
            }
        }

        let branch_ref = format!("refs/heads/{branch}");
        let resolved_oid = match git_text(
            &repo,
            &["rev-parse", "--verify", &format!("{branch_ref}^{{commit}}")],
        ) {
            Ok(oid) => oid.trim().to_string(),
            Err(err) => {
                outcomes[idx] = Some(failed_batch_outcome(
                    lane,
                    before_oid.as_deref(),
                    lane.source_oid.clone(),
                    "invalid_argument",
                    format!("Branch {branch:?} could not be resolved: {}", err.message()),
                    Vec::new(),
                    None,
                ));
                continue;
            }
        };

        if let Some(expected) = lane
            .source_oid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if expected != resolved_oid {
                outcomes[idx] = Some(failed_batch_outcome(
                    lane,
                    before_oid.as_deref(),
                    Some(resolved_oid.clone()),
                    "moved",
                    format!(
                        "Branch {branch} moved from {} to {} before landing",
                        &expected[..expected.len().min(12)],
                        &resolved_oid[..resolved_oid.len().min(12)]
                    ),
                    Vec::new(),
                    None,
                ));
                continue;
            }
        }

        let squash = lane.squash.unwrap_or(false);
        let merge_flag = if squash { "--squash" } else { "--no-edit" };
        fold.record(judge(
            repo_path,
            &GateArgv::plain_line(&["git", "merge", merge_flag, branch]),
        )?);

        let mut req = land_request_from_window(&repo, branch, &target, &resolved_oid);
        req.squash = squash;
        req.commit_message = lane.commit_message.clone();
        req.hot_files = lane.hot_files.clone().unwrap_or_default();
        req.verify_in_scratch = lane.verify_in_scratch.unwrap_or(true);
        queued_indices.push(idx);
        requests.push(req);
    }

    let mut plan_applied = false;
    let mut plan_degraded_reason: Option<String> = None;
    let depth_info = crate::engine::land_queue::global_land_queue()
        .effective_speculative_depth_with_reason(&repo, &target);

    let restack_mode = restack_mode_now()?;
    // Read before any ref moves, any worktree goes and any branch is deleted.
    let stack = if restack_mode == crate::engine::land_queue::PostLandRestackMode::Off {
        Ok(Vec::new())
    } else {
        crate::commands::commit_graph::stack_hierarchy_for_repo(repo_path)
            .and_then(crate::engine::post_land_restack::complete_stack)
    };

    let mut landed_branches: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut teardown_indices: Vec<usize> = Vec::new();

    if !requests.is_empty() {
        let queue_outcomes =
            crate::engine::land_queue::global_land_queue().submit_batch_with_plan_static(requests);
        for (idx, (res, plan_meta)) in queued_indices.into_iter().zip(queue_outcomes) {
            if plan_meta.plan_applied {
                plan_applied = true;
            }
            if plan_degraded_reason.is_none() {
                plan_degraded_reason = plan_meta.degraded_reason.clone();
            }
            let lane = &lanes[idx];
            let mut outcome = match res {
                Ok(landed) if landed.reverted_by.is_some() => failed_batch_outcome(
                    lane,
                    before_oid.as_deref(),
                    Some(landed.source_oid),
                    "refused",
                    format!(
                        "{} already landed on {} as {} (AlreadyLanded), but that landing was reverted by {}; worktree and branch were kept.",
                        landed.branch,
                        landed.target_branch,
                        landed.landed_oid,
                        landed.reverted_by.as_deref().unwrap_or("")
                    ),
                    Vec::new(),
                    None,
                ),
                Ok(landed) => {
                    landed_branches.insert(landed.branch.clone());
                    if remove_worktrees {
                        teardown_indices.push(idx);
                    }
                    WorktreeMergeBatchOutcome {
                        branch: landed.branch,
                        worktree_path: lane.worktree_path.clone(),
                        ok: true,
                        already_landed: landed.already_landed,
                        source_oid: Some(landed.source_oid),
                        landed_oid: Some(landed.landed_oid),
                        before_oid: before_oid.clone(),
                        batch_tip: Some(landed.batch_tip),
                        checkout_advanced: landed.checkout_advanced,
                        checkout_note: landed.checkout_note,
                        green_ref_note: landed.green_ref_note,
                        would_refuse: landed.would_refuse,
                        scan_note: landed.scan_note,
                        worktree_removed: false,
                        removal_error: None,
                        branch_deleted: false,
                        branch_error: None,
                        error_code: None,
                        error: None,
                        conflict_paths: Vec::new(),
                        held_reason: None,
                        plan_batch_index: None,
                        plan_degraded_reason: None,
                        proposal_ref: None,
                        auto_resolved: landed.auto_resolved,
                        speculative_train_hits: landed.telemetry.speculative_train_hits,
                        train_invalidations: landed.telemetry.train_invalidations,
                        bisection_steps: landed.telemetry.bisection_steps,
                        bisection_depth: landed.telemetry.bisection_depth,
                        tree_verify_cache_hits: landed.telemetry.tree_verify_cache_hits,
                        cas_attempts: landed.telemetry.cas_attempts,
                    }
                }
                Err(err) => {
                    let (code, message, conflict_paths, held_reason) = land_error_parts(err);
                    failed_batch_outcome(
                        lane,
                        before_oid.as_deref(),
                        lane.source_oid.clone(),
                        code,
                        message,
                        conflict_paths,
                        held_reason,
                    )
                }
            };
            outcome.plan_batch_index = plan_meta.batch_index;
            outcome.plan_degraded_reason = plan_meta.degraded_reason;
            outcome.proposal_ref = plan_meta.proposal_ref;
            outcomes[idx] = Some(outcome);
        }
    }

    // A landing can take long, and somebody may have turned it down meanwhile. Never
    // up: with "off" the stack was not read. When it cannot be read any more, nothing
    // is rewritten unasked.
    let restack_mode = restack_mode
        .min(restack_mode_now().unwrap_or(crate::engine::land_queue::PostLandRestackMode::Suggest));
    // Before the landed branches go: they show where the others were cut.
    let restacked = crate::engine::post_land_restack::after_landing(
        repo_path,
        &repo,
        &target,
        restack_mode,
        stack,
        &landed_branches,
        &crate::engine::post_land_restack::Checks {
            gate: &|argv| judge(repo_path, argv).map(|verdict| fold.record(verdict)),
            worktree_free: &|path| super::restack::worktree_free(workbench, repo_path, path),
            auto_resolve: crate::tool_config::personal_auto_resolve_conflicts(),
        },
    );

    if remove_worktrees {
        for idx in teardown_indices {
            let lane = &lanes[idx];
            let Some(outcome) = outcomes[idx].as_mut() else {
                continue;
            };
            // These are asked here, after the restack, which may have taken a while.
            let kept = crate::harness::branch_protection::lane_hold(
                std::path::Path::new(repo_path),
                &outcome.branch,
            );
            if kept.is_some() {
                // Said once: about the worktree when the lane has one.
                if lane
                    .worktree_path
                    .as_deref()
                    .is_some_and(|p| !p.trim().is_empty())
                {
                    outcome.removal_error = kept;
                } else {
                    outcome.branch_error = kept;
                }
                continue;
            }
            let mut safe_to_delete_branch = true;
            let landed_oid = outcome.source_oid.clone().unwrap_or_default();
            if let Err(moved) =
                GitWriter::landed_branch_unmoved(&repo, &outcome.branch, &landed_oid)
            {
                outcome.branch_error = Some(moved.into_message());
                safe_to_delete_branch = false;
            }
            if let Some(wt_path) = lane
                .worktree_path
                .as_deref()
                .map(str::trim)
                .filter(|s| safe_to_delete_branch && !s.is_empty())
            {
                let clean = crate::engine::worktree::user_changed_paths(wt_path)
                    .map(|(dirty, truncated)| dirty.is_empty() && !truncated)
                    .unwrap_or(false);
                if let Some(kept) =
                    crate::engine::worktree::not_the_lane_of(wt_path, &outcome.branch)
                {
                    outcome.removal_error = Some(kept);
                    safe_to_delete_branch = false;
                } else if !clean {
                    outcome.removal_error = Some(
                        "The worktree has uncommitted changes or could not be checked, so it was kept."
                            .to_string(),
                    );
                    safe_to_delete_branch = false;
                } else {
                    let remove_argv = crate::engine::worktree::remove_worktree_argv(wt_path, false);
                    match judge(repo_path, &remove_argv.line()) {
                        Ok(v) => {
                            fold.record(v);
                            // It was free before the landing. Somebody can have started
                            // to work in it since, and it may have files git ignores.
                            match crate::engine::worktree::remove_worktree_after_check(
                                repo_path,
                                wt_path,
                                false,
                                HookCaller::Person,
                                &mut |at| {
                                    workbench.refuse_if_in_use(at).map_err(CommandError::from)
                                },
                            ) {
                                Ok(_) => outcome.worktree_removed = true,
                                Err(err) => {
                                    outcome.removal_error = Some(err.message().to_string());
                                    safe_to_delete_branch = false;
                                }
                            }
                        }
                        Err(err) => {
                            outcome.removal_error = Some(err);
                            safe_to_delete_branch = false;
                        }
                    }
                }
            }

            if let Some(why) = &restacked.keep_landed {
                outcome.branch_error.get_or_insert_with(|| why.clone());
                safe_to_delete_branch = false;
            }
            if safe_to_delete_branch {
                let force_del = lane.squash.unwrap_or(false);
                match GitWriter::delete_branch_argv(&outcome.branch, force_del) {
                    Ok(del_argv) => {
                        let del_refs: Vec<&str> = del_argv.iter().map(String::as_str).collect();
                        match judge(repo_path, &GateArgv::plain_line(&del_refs)) {
                            Ok(v) => {
                                fold.record(v);
                                match GitWriter::delete_landed_branch(
                                    repo_path,
                                    &outcome.branch,
                                    force_del,
                                    &landed_oid,
                                ) {
                                    Ok(later) => {
                                        outcome.branch_deleted = true;
                                        outcome.branch_error = later;
                                    }
                                    Err(err) => {
                                        outcome.branch_error = Some(err.message().to_string());
                                    }
                                }
                            }
                            Err(err) => outcome.branch_error = Some(err),
                        }
                    }
                    Err(err) => outcome.branch_error = Some(err.message().to_string()),
                }
            }
        }
    }

    let after_oid = git_text(&repo, &["rev-parse", "--verify", &target_ref])
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let final_outcomes = outcomes
        .into_iter()
        .enumerate()
        .map(|(idx, opt)| {
            opt.unwrap_or_else(|| {
                failed_batch_outcome(
                    &lanes[idx],
                    before_oid.as_deref(),
                    lanes[idx].source_oid.clone(),
                    "failed",
                    "batch merge produced no outcome".to_string(),
                    Vec::new(),
                    None,
                )
            })
        })
        .collect();

    Ok(WorktreeMergeBatchResult {
        target_branch: target,
        before_oid,
        after_oid,
        policy: fold.finish().unwrap_or_else(no_git_verdict),
        plan_applied,
        plan_degraded_reason,
        effective_speculative_depth: depth_info.effective_depth,
        governor_clamp_reason: depth_info.clamp_reason,
        post_land_restack_mode: restack_mode.as_str().to_string(),
        restack_steps: restacked.steps,
        restack_id: restacked.record_id,
        restack_note: restacked.note,
        outcomes: final_outcomes,
    })
}

/// Reflink-copies the repository's ignored dependency caches into one of its
/// worktrees. A cache that could not be copied whole fails the call.
#[tauri::command(async)]
pub async fn cmd_worktree_cow_sync(
    repo_path: String,
    target_path: String,
) -> Result<Vec<crate::engine::cow_clone::ReflinkResult>, IpcError> {
    off_thread(move || {
        let repo = crate::engine::validate_repo(&repo_path)?;
        // The target comes from the webview. Only a checkout git lists as a
        // worktree of this repository receives caches — one `git worktree
        // list`, no scan of any worktree. Any other existing directory used to
        // be filled with the anchor's caches and links.
        let family = crate::engine::worktree::resolve_worktree_family(&repo_path, &target_path)?;
        crate::engine::cow_clone::reflink_ignored_caches(
            &repo,
            &family.worktree,
            &crate::engine::cow_clone::CacheSelection::for_new_worktree(),
        )
    })
    .await
}

/// Discovers live portless and localhost dev server routes for a worktree.
#[tauri::command(async)]
pub async fn cmd_worktree_routes(
    worktree_path: String,
    branch: Option<String>,
) -> Result<Vec<crate::engine::portless::WorktreeRouteInfo>, IpcError> {
    off_thread(move || {
        Ok(crate::engine::portless::detect_worktree_routes(
            &worktree_path,
            branch.as_deref(),
        ))
    })
    .await
}

/// Provides a high-density 1-line diff & status summary of a worktree.
#[tauri::command(async)]
pub async fn cmd_worktree_ai_summary(
    repo_path: String,
    worktree_path: String,
    branch: Option<String>,
) -> Result<String, IpcError> {
    off_thread(move || worktree_ai_summary(&repo_path, &worktree_path, branch.as_deref())).await
}

/// Body of [`cmd_worktree_ai_summary`].
pub(super) fn worktree_ai_summary(
    repo_path: &str,
    worktree_path: &str,
    branch: Option<&str>,
) -> Result<String, CommandError> {
    let wt = std::path::Path::new(worktree_path);
    if !wt.exists() {
        return Err("Worktree path does not exist".into());
    }
    // Each measurement below reads a failed git as "absent", and with all
    // three absent the summary used to say "Worktree clean". A read that
    // produced no answer fails the summary instead, with its own cause —
    // a deferral keeps its marker, so the call is asked again later.
    let failures = crate::engine::process::process_failures();
    let diff_stat = crate::engine::worktree::measure_diff_stat(wt);
    let repo = crate::engine::validate_repo(repo_path).ok();
    let divergence = repo
        .as_ref()
        .and_then(|r| crate::engine::worktree::measure_main_divergence(r, branch));
    let log_out = git_text(wt, &["log", "-1", "--pretty=%s"]).unwrap_or_default();
    if crate::engine::process::process_failures() != failures {
        return Err(crate::engine::process::last_process_failure()
            .unwrap_or_else(|| "a git read for the worktree summary produced no answer".into()));
    }
    let last_msg = log_out.trim();

    let mut parts = Vec::new();
    if let Some(stat) = diff_stat {
        if stat.files_changed > 0 {
            parts.push(format!(
                "HEAD±: {} files (+{}, -{})",
                stat.files_changed, stat.insertions, stat.deletions
            ));
        } else {
            parts.push("HEAD±: clean".to_string());
        }
    }
    if let Some(div) = divergence {
        if div.ahead > 0 || div.behind > 0 {
            parts.push(format!("base↕: +{} -{}", div.ahead, div.behind));
        } else {
            parts.push("base↕: synced".to_string());
        }
    }
    if !last_msg.is_empty() {
        parts.push(format!("tip: \"{last_msg}\""));
    }
    if parts.is_empty() {
        Ok("Worktree clean".to_string())
    } else {
        Ok(parts.join(" · "))
    }
}

#[derive(Debug, Serialize)]
pub struct InboxSnapshot {
    pub ok: bool,
    pub repo_path: String,
    pub threads: Vec<crate::engine::agent_bus::AgentInboxThread>,
    pub lanes: Vec<crate::engine::agent_bus::AgentLaneClaim>,
    /// The default peer listing: exited, dormant and day-old resumable sessions are left out
    /// and counted in `peers_hidden`, as `waylode_agent_peers` does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peers: Vec<crate::engine::agent_bus::ReconciledPeer>,
    pub peers_hidden: crate::mcp::a2a::HiddenPeerCounts,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handoffs: Vec<crate::engine::agent_bus::AgentWorkHandoff>,
    pub total: usize,
    /// Whether `limit` left threads out of `threads`.
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct InboxMessageReceipt {
    pub ok: bool,
    pub thread_key: Option<String>,
    pub message: crate::engine::agent_bus::AgentBusMessage,
    /// What became of the message: `bus_only` when it reached nobody. The words are
    /// `waylode_agent_send`'s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_outcome: Option<String>,
    /// What the person should know about it, when there is something: that the recipient's name
    /// reaches nobody, why the message does not go to another host, or that the answered thread
    /// had no open ask.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Why nobody was handed a message, when its delivery says so.
fn why_not_delivered(delivery: &serde_json::Value) -> Option<&str> {
    let on_another_host = delivery["to_peer"]
        .as_str()
        .is_some_and(crate::engine::agent_bus::remote::is_remote_peer_id);
    // An agent of another host is found, so nothing is unresolved: why the message stays here is
    // said of its mailbox.
    let said = if on_another_host && delivery["delivery_outcome"] == "bus_only" {
        &delivery["mailbox"]
    } else {
        &delivery["unresolved_target"]
    };
    said["detail"].as_str()
}

/// Hands the rows of a person's post to the agents they name, and says what became of them. The
/// receipt is the first row's; its note also names every other agent that nothing could be handed
/// to, and every one no session of which was seen running. A name that reaches nobody is not an error, since the
/// agent may register later, but the person is told.
fn handed_over(
    repo_path: &str,
    thread_key: Option<String>,
    messages: Vec<crate::engine::agent_bus::AgentBusMessage>,
    note: Option<String>,
) -> Result<InboxMessageReceipt, CommandError> {
    let mut delivery_outcome = None;
    let mut notes: Vec<String> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let delivery = crate::mcp::a2a::deliver_posted_message(repo_path, message);
        let outcome = delivery["delivery_outcome"].as_str();
        let why = why_not_delivered(&delivery);
        match (index, &message.to_agent) {
            // The app says of the first one that it was not delivered, from its outcome.
            (0, _) => {
                delivery_outcome = outcome.map(str::to_string);
                notes.extend(why.map(str::to_string));
            }
            (_, Some(to)) if outcome == Some("bus_only") => {
                let why = why.map(|why| format!(" ({why})")).unwrap_or_default();
                notes.push(format!("Not delivered to {to}{why}."));
            }
            _ => {}
        }
        if let (Some(to), Some("requires_resume")) = (&message.to_agent, outcome) {
            notes.push(format!(
                "No session of {to} was seen running: it may read this only once that session is \
                 resumed."
            ));
        }
    }
    notes.extend(note);
    let message = messages
        .into_iter()
        .next()
        .ok_or_else(|| CommandError::plain("the message was not stored"))?;
    Ok(InboxMessageReceipt {
        ok: true,
        thread_key,
        message,
        delivery_outcome,
        note: (!notes.is_empty()).then(|| notes.join(" ")),
    })
}

/// What a person posts from the app.
struct PersonsPost<'a> {
    from_agent: &'a str,
    to_agent: Option<&'a str>,
    thread_key: Option<&'a str>,
    kind: &'a str,
    body: &'a str,
    branch: Option<&'a str>,
    /// Which asks it ends, when it is a reply on a thread.
    ends: crate::engine::agent_bus::ReplyEnds,
}

/// Posts it and hands it over. A reply on a thread, and a note there that is addressed to the
/// person, go to whom [`crate::engine::agent_bus::post_persons_reply`] says; anything else goes
/// where it is addressed.
fn post_from_person(
    repo_path: &str,
    post: &PersonsPost<'_>,
) -> Result<InboxMessageReceipt, CommandError> {
    use crate::engine::agent_bus;

    let on_thread = match post.kind.trim() {
        "reply" | "answer" => true,
        "note" => post
            .to_agent
            .is_some_and(agent_bus::is_reserved_person_name),
        _ => false,
    };
    let thread_key = post.thread_key.map(str::trim).filter(|key| !key.is_empty());
    if let Some(thread_key) = thread_key.filter(|_| on_thread) {
        return reply_from_person(repo_path, thread_key, post);
    }
    let recipient = crate::mcp::a2a::recipient_of(repo_path, post.to_agent);
    let message = agent_bus::post_thread_message(
        repo_path,
        agent_bus::MessageOrigin::Person,
        post.from_agent,
        recipient.stored.as_deref(),
        post.thread_key,
        post.kind,
        post.body,
        post.branch,
    )?;
    let thread_key = message.thread_key.clone();
    handed_over(repo_path, thread_key, vec![message], None)
}

fn reply_from_person(
    repo_path: &str,
    thread_key: &str,
    post: &PersonsPost<'_>,
) -> Result<InboxMessageReceipt, CommandError> {
    use crate::engine::agent_bus::{
        is_reserved_person_name, post_persons_reply, PersonsReply, ReplyEnds,
    };

    // Stored under the agent's own id, as any other post is: `<name>@<host>` reaches an agent of
    // another host only that way. A person's name stays, since it addresses the thread.
    let named = post.to_agent.map(|name| {
        let known = (!is_reserved_person_name(name))
            .then(|| crate::mcp::a2a::recipient_of(repo_path, Some(name)).stored);
        known.flatten().unwrap_or_else(|| name.to_string())
    });
    let reply = PersonsReply {
        to: named.as_deref(),
        ends: post.ends,
    };
    let answer = post_persons_reply(
        repo_path,
        post.from_agent,
        thread_key,
        post.kind.trim(),
        post.body,
        post.branch,
        reply,
    )?;
    // Only the answer form of an ask expects one to be open.
    let expects_ask = post.ends == ReplyEnds::AskedByOthers;
    let note = crate::mcp::a2a::answer_note(&answer)
        .filter(|_| expects_ask || answer.incomplete.is_some());
    handed_over(
        repo_path,
        Some(thread_key.to_string()),
        answer.messages,
        note,
    )
}

#[derive(Debug, Serialize)]
pub struct AgentPeersSnapshot {
    pub ok: bool,
    pub repo_path: String,
    /// The default peer listing; what it left out is counted in `peers_hidden`.
    pub peers: Vec<crate::engine::agent_bus::ReconciledPeer>,
    pub peers_hidden: crate::mcp::a2a::HiddenPeerCounts,
    pub handoffs: Vec<crate::engine::agent_bus::AgentWorkHandoff>,
}

#[derive(Debug, Serialize)]
pub struct AgentHandoffReceipt {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handoff: Option<crate::engine::agent_bus::AgentWorkHandoff>,
    pub handoffs: Vec<crate::engine::agent_bus::AgentWorkHandoff>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<crate::engine::agent_bus::AgentBusMessage>,
}

/// Reads persistent Agent Inbox threads plus active registered agent lanes,
/// reconciled peers, and structured work handoffs.
#[tauri::command(async)]
pub async fn cmd_inbox_read(
    repo_path: String,
    agent_id: Option<String>,
    status: Option<String>,
    thread_key: Option<String>,
    limit: Option<usize>,
) -> Result<InboxSnapshot, IpcError> {
    off_thread(move || {
        // The handoff records are read again below, and there a failure fails the call.
        let listing = crate::engine::agent_bus::list_inbox_threads_reporting(
            &repo_path,
            crate::engine::agent_bus::InboxThreadFilter {
                agent_id,
                status,
                thread_key: thread_key
                    .map(|key| key.trim().to_string())
                    .filter(|key| !key.is_empty()),
                limit: Some(limit.unwrap_or(100)),
                ..Default::default()
            },
        )?;
        let lanes = crate::engine::agent_bus::list_lanes(&repo_path)?;
        let (peers, peers_hidden) = listed_peers(&repo_path, false)?;
        let handoffs = crate::engine::agent_bus::list_work_handoffs(&repo_path, None, None)?;
        Ok(InboxSnapshot {
            ok: true,
            repo_path,
            truncated: listing.total > listing.threads.len(),
            threads: listing.threads,
            lanes,
            peers,
            peers_hidden,
            handoffs,
            total: listing.total,
        })
    })
    .await
}

/// Posts a structured Vespin ask (`decide`, `do`, `answer`, `review`) or thread
/// update onto `<git-common-dir>/gitpulse/lanes/messages.json`.
#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_inbox_post(
    repo_path: String,
    from_agent: String,
    to_agent: Option<String>,
    thread_key: String,
    kind: Option<String>,
    title: Option<String>,
    body: String,
    branch: Option<String>,
) -> Result<InboxMessageReceipt, IpcError> {
    off_thread(move || {
        crate::repository_trust::require(std::path::Path::new(&repo_path))?;
        crate::engine::process::mark_user_action(&repo_path);
        let effective_kind = kind.as_deref().unwrap_or("ask");
        let effective_body =
            if let Some(title_str) = title.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
                if let Ok(mut parsed) = serde_json::from_str::<serde_json::Value>(&body) {
                    if let Some(obj) = parsed.as_object_mut() {
                        if !obj.contains_key("title") {
                            obj.insert(
                                "title".to_string(),
                                serde_json::Value::String(title_str.to_string()),
                            );
                        }
                        serde_json::to_string(&parsed).unwrap_or_else(|_| body.clone())
                    } else {
                        body.clone()
                    }
                } else {
                    serde_json::json!({
                        "title": title_str,
                        "text": body,
                    })
                    .to_string()
                }
            } else {
                body
            };
        let post = PersonsPost {
            from_agent: &from_agent,
            to_agent: to_agent.as_deref(),
            thread_key: Some(&thread_key),
            kind: effective_kind,
            body: &effective_body,
            branch: branch.as_deref(),
            ends: Default::default(),
        };
        post_from_person(&repo_path, &post)
    })
    .await
}

/// Posts a reply or direct/broadcast coordination message onto `messages.json`. A reply on a thread
/// answers the agents that wait for a person there (see [`post_from_person`]); with `settle` it
/// ends every ask there.
#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_worktree_send_message(
    repo_path: String,
    from_agent: String,
    to_agent: Option<String>,
    thread_key: Option<String>,
    kind: Option<String>,
    body: String,
    branch: Option<String>,
    settle: Option<bool>,
) -> Result<InboxMessageReceipt, IpcError> {
    off_thread(move || {
        crate::repository_trust::require(std::path::Path::new(&repo_path))?;
        crate::engine::process::mark_user_action(&repo_path);
        let post = PersonsPost {
            from_agent: &from_agent,
            to_agent: to_agent.as_deref(),
            thread_key: thread_key.as_deref(),
            kind: kind.as_deref().unwrap_or("note"),
            body: &body,
            branch: branch.as_deref(),
            ends: if settle.unwrap_or(false) {
                crate::engine::agent_bus::ReplyEnds::All
            } else {
                Default::default()
            },
        };
        post_from_person(&repo_path, &post)
    })
    .await
}

/// Withdraws an open structured ask in `thread_key`.
#[tauri::command(async)]
pub async fn cmd_inbox_withdraw(
    repo_path: String,
    from_agent: String,
    thread_key: String,
    reason: String,
) -> Result<InboxMessageReceipt, IpcError> {
    off_thread(move || {
        crate::repository_trust::require(std::path::Path::new(&repo_path))?;
        crate::engine::process::mark_user_action(&repo_path);
        let done = crate::engine::agent_bus::withdraw_open_ask(
            &repo_path,
            crate::engine::agent_bus::MessageOrigin::Person,
            &from_agent,
            &thread_key,
            &reason,
            Default::default(),
        )?;
        let retracted = crate::mcp::a2a::retract_withdrawn_asks(&repo_path, &done);
        let message = done
            .messages
            .into_iter()
            .next()
            .ok_or_else(|| CommandError::plain("the withdrawal was not stored"))?;
        let said = |key: &str| retracted[key].as_str().map(str::to_string);
        Ok(InboxMessageReceipt {
            ok: true,
            thread_key: Some(thread_key),
            message,
            delivery_outcome: said("delivery_outcome"),
            note: said("note").or_else(|| said("mailbox_error")),
        })
    })
    .await
}

/// Posts what a person entered in the answer form of a structured ask on `thread_key`. It ends every
/// ask that somebody else has open there.
#[tauri::command(async)]
pub async fn cmd_inbox_answer(
    repo_path: String,
    from_agent: String,
    thread_key: String,
    body: String,
) -> Result<InboxMessageReceipt, IpcError> {
    off_thread(move || {
        crate::repository_trust::require(std::path::Path::new(&repo_path))?;
        crate::engine::process::mark_user_action(&repo_path);
        let post = PersonsPost {
            from_agent: &from_agent,
            to_agent: None,
            thread_key: Some(&thread_key),
            kind: "reply",
            body: &body,
            branch: None,
            ends: crate::engine::agent_bus::ReplyEnds::AskedByOthers,
        };
        reply_from_person(&repo_path, &thread_key, &post)
    })
    .await
}

/// The reconciled peers the app lists, and what that listing left out. By default that is the
/// MCP default listing; `include_hidden` lists every peer (as `include_exited` does there), with
/// nothing counted as hidden, so a person can still find an exited peer that holds claims.
fn listed_peers(
    repo_path: &str,
    include_hidden: bool,
) -> Result<
    (
        Vec<crate::engine::agent_bus::ReconciledPeer>,
        crate::mcp::a2a::HiddenPeerCounts,
    ),
    CommandError,
> {
    let mut peers = crate::engine::agent_bus::list_reconciled_peers(repo_path)?;
    if include_hidden {
        return Ok((peers, crate::mcp::a2a::HiddenPeerCounts::default()));
    }
    let hidden = crate::mcp::a2a::retain_default_visible_peers(
        &mut peers,
        crate::engine::agent_bus::now_epoch_ms(),
    );
    Ok((peers, hidden))
}

/// Lists reconciled peers (`peers.json` + OS/lock/transcript truth) by the default listing,
/// or every peer with `include_hidden`, and durable structured work handoffs (`handoffs.json`).
#[tauri::command(async)]
pub async fn cmd_agent_peers(
    repo_path: String,
    include_hidden: Option<bool>,
) -> Result<AgentPeersSnapshot, IpcError> {
    off_thread(move || {
        let (peers, peers_hidden) = listed_peers(&repo_path, include_hidden.unwrap_or(false))?;
        let handoffs = crate::engine::agent_bus::list_work_handoffs(&repo_path, None, None)?;
        Ok(AgentPeersSnapshot {
            ok: true,
            repo_path,
            peers,
            peers_hidden,
            handoffs,
        })
    })
    .await
}

/// Creates, transitions, or lists durable structured work handoffs (`lanes/handoffs.json`).
#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_agent_handoff(
    repo_path: String,
    action: String,
    actor_peer: Option<String>,
    handoff_id: Option<String>,
    to_peer: Option<String>,
    title: Option<String>,
    summary: Option<String>,
    files: Option<Vec<String>>,
    symbols: Option<Vec<String>>,
    worktree_path: Option<String>,
    branch: Option<String>,
    base_commit: Option<String>,
    head_commit: Option<String>,
    acceptance_criteria: Option<Vec<String>>,
    verification_commands: Option<Vec<String>>,
    task_id: Option<String>,
    transfer_claims: Option<bool>,
    result_summary: Option<String>,
    status: Option<String>,
) -> Result<AgentHandoffReceipt, IpcError> {
    off_thread(move || {
        let normalized_action = action.trim().to_ascii_lowercase();
        if normalized_action == "list" {
            let status_filter = status
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "all")
                .map(crate::engine::agent_bus::HandoffStatus::parse)
                .transpose()?;
            let handoffs = crate::engine::agent_bus::list_work_handoffs(
                &repo_path,
                actor_peer.as_deref(),
                status_filter,
            )?;
            return Ok(AgentHandoffReceipt {
                ok: true,
                handoff: None,
                handoffs,
                message: None,
            });
        }

        crate::repository_trust::require(std::path::Path::new(&repo_path))?;
        crate::engine::process::mark_user_action(&repo_path);
        let actor = actor_peer
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("developer")
            .to_string();

        if normalized_action == "offer" {
            // The same offer the MCP tool makes (envelope, base commit, record and offer row
            // under one lock); delivery to a live peer is left to the app, as it always was.
            let offered = crate::mcp::handoff_tools::record_offer(
                &crate::mcp::handoff_tools::OfferParams {
                    repo_path: repo_path.clone(),
                    origin: crate::engine::agent_bus::MessageOrigin::Person,
                    from_peer: actor,
                    to_peer: to_peer.unwrap_or_default(),
                    title: title.unwrap_or_default(),
                    summary,
                    acceptance: acceptance_criteria.unwrap_or_default(),
                    files: files.unwrap_or_default(),
                    symbols: symbols.unwrap_or_default(),
                    steps: Vec::new(),
                    notes: None,
                    verification_commands: verification_commands.unwrap_or_default(),
                    include_uncommitted: false,
                    force_ignored: false,
                    task_id,
                    job_id: None,
                    branch,
                    worktree_path,
                    base_commit,
                    handoff_id,
                    transfer_claims: transfer_claims.unwrap_or(false),
                    include_change_brief: false,
                    route: super::policy::app_route(),
                },
            )
            .map_err(CommandError::plain)?;
            let handoffs = crate::engine::agent_bus::list_work_handoffs(&repo_path, None, None)?;
            return Ok(AgentHandoffReceipt {
                ok: true,
                handoff: Some(offered.record),
                handoffs,
                message: Some(offered.message),
            });
        }

        let next_status = match normalized_action.as_str() {
            "accept" => crate::engine::agent_bus::HandoffStatus::Accepted,
            "decline" => crate::engine::agent_bus::HandoffStatus::Declined,
            "progress" | "in_progress" => crate::engine::agent_bus::HandoffStatus::InProgress,
            "complete" | "completed" => crate::engine::agent_bus::HandoffStatus::Completed,
            "fail" | "failed" => crate::engine::agent_bus::HandoffStatus::Failed,
            "block" | "blocked" => crate::engine::agent_bus::HandoffStatus::Blocked,
            "cancel" | "cancelled" => crate::engine::agent_bus::HandoffStatus::Cancelled,
            other => {
                return Err(CommandError::plain(format!(
                    "Unsupported handoff action '{other}'; expected list, offer, accept, decline, progress, complete, fail, block, or cancel."
                )));
            }
        };
        let target_id = handoff_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| CommandError::plain("handoff_id is required for handoff transitions."))?;
        let (handoff, message) = crate::engine::agent_bus::transition_work_handoff(
            &repo_path,
            crate::engine::agent_bus::MessageOrigin::Person,
            &actor,
            target_id,
            next_status,
            result_summary.as_deref(),
            head_commit.as_deref(),
        )?;
        let handoffs = crate::engine::agent_bus::list_work_handoffs(&repo_path, None, None)?;
        Ok(AgentHandoffReceipt {
            ok: true,
            handoff: Some(handoff),
            handoffs,
            message: Some(message),
        })
    })
    .await
}

/// Atomically transfers file and symbol claims from `from_peer` to `to_peer`
/// across `lanes/claims.json` and `file-claims.jsonl`.
#[tauri::command(async)]
pub async fn cmd_claim_transfer(
    repo_path: String,
    from_peer: String,
    to_peer: String,
    files: Option<Vec<String>>,
    symbols: Option<Vec<String>>,
    worktree_path: Option<String>,
) -> Result<crate::engine::agent_bus::ClaimTransferResult, IpcError> {
    off_thread(move || {
        crate::repository_trust::require(std::path::Path::new(&repo_path))?;
        crate::engine::process::mark_user_action(&repo_path);
        crate::engine::agent_bus::execute_claim_transfer(
            crate::engine::agent_bus::ClaimTransferRequest {
                repo_path,
                from_peer,
                to_peer,
                files: files.unwrap_or_default(),
                symbols: symbols.unwrap_or_default(),
                worktree_path,
            },
        )
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::post_land_restack::{PostLandRestackStep, RestackStatus};
    use std::cell::RefCell;

    #[test]
    fn the_inbox_and_peers_commands_list_peers_by_the_default_listing() {
        let anchor_dir = crate::codeintel::tests::repo_with_one_generation();
        let anchor = anchor_dir.path().to_str().unwrap();
        crate::test_support::trust_repo(anchor_dir.path());
        let lanes = anchor_dir.path().join(".git/gitpulse/lanes");
        std::fs::create_dir_all(&lanes).unwrap();
        let now = crate::engine::agent_bus::now_epoch_ms();
        // A process that is gone and left no transcript is exited and left out; this test
        // process is alive, so a record naming it is listed.
        let me = std::process::id();
        let my_start =
            crate::workbench::process_birth::started_unix_nanos(me).expect("own start time");
        let state = serde_json::json!({ "peers": [
            { "peer_id": "claude:gone", "provider": "claude", "surface": "external_cli",
              "worktree_path": anchor, "turn_state": "idle", "updated_at_ms": now,
              "pid": 2_000_000_000u32, "proc_start_ns": 1u64 },
            { "peer_id": "claude:alive", "provider": "claude", "surface": "external_cli",
              "worktree_path": anchor, "turn_state": "idle", "updated_at_ms": now,
              "pid": me, "proc_start_ns": my_start },
        ]});
        std::fs::write(
            lanes.join("peers.json"),
            serde_json::to_vec(&state).unwrap(),
        )
        .unwrap();

        let all = crate::engine::agent_bus::list_reconciled_peers(anchor).unwrap();
        let gone = all
            .iter()
            .find(|p| p.record.peer_id == "claude:gone")
            .expect("the stored exited record is reconciled");
        assert_eq!(gone.liveness, "exited", "{all:?}");

        let (listed, hidden) = listed_peers(anchor, false).unwrap();
        assert_eq!(hidden.exited, 1, "{hidden:?}");
        assert!(
            !listed.iter().any(|p| p.record.peer_id == "claude:gone"),
            "{listed:?}"
        );
        assert!(
            listed.iter().any(|p| p.record.peer_id == "claude:alive"),
            "{listed:?}"
        );
        assert_eq!(
            listed.len() + hidden.total(),
            all.len(),
            "every reconciled peer is either listed or counted"
        );

        // Asked for everything, the exited peer is listed and nothing is counted as hidden.
        let (everything, none_hidden) = listed_peers(anchor, true).unwrap();
        assert_eq!(none_hidden.total(), 0);
        assert!(
            everything.iter().any(|p| p.record.peer_id == "claude:gone"),
            "{everything:?}"
        );
        assert_eq!(everything.len(), all.len());
    }

    #[test]
    fn a_persons_reply_to_an_agent_of_another_host_says_why_it_stays_here() {
        let dir = crate::test_support::git_repo();
        let repo = dir.path().to_str().unwrap();
        crate::test_support::trust_repo(dir.path());
        let lanes = dir.path().join(".git/gitpulse/lanes");
        std::fs::create_dir_all(&lanes).unwrap();
        // What an imported packet leaves: the other host and the agent on it.
        let known = serde_json::json!({ "hosts": [{
            "host_id": "0123456789abcdef", "label": "laptop",
            "last_seen_ms": crate::engine::agent_bus::now_epoch_ms(),
            "peers": [{ "peer_id": "claude:bob", "provider": "claude", "callsign": "bob" }],
        }]});
        std::fs::write(lanes.join("remote_peers.json"), known.to_string()).unwrap();

        let bob = "remote:0123456789abcdef:claude:bob";
        let post = |to: &str, thread: &str, kind: &str| {
            let post = PersonsPost {
                from_agent: "developer",
                to_agent: Some(to),
                thread_key: Some(thread),
                kind,
                body: "use 8080",
                branch: None,
                ends: Default::default(),
            };
            post_from_person(repo, &post).unwrap()
        };
        for to in [bob, "bob@laptop"] {
            for kind in ["reply", "note"] {
                let receipt = post(to, "plan", kind);
                assert_eq!(receipt.delivery_outcome.as_deref(), Some("bus_only"));
                assert_eq!(receipt.message.to_agent.as_deref(), Some(bob));
                let note = receipt.note.expect("the reason");
                assert!(note.starts_with("not_an_agent:"), "{note}");
            }
        }

        // The same is said when another agent, who waits on the thread, gets the reply first.
        crate::engine::agent_bus::post_peer_message(
            repo,
            crate::engine::agent_bus::MessageOrigin::Agent,
            "claude:waits",
            Some("developer"),
            Some("port"),
            "ask",
            "which port?",
            None,
            None,
            1,
            crate::engine::agent_bus::DEFAULT_MAX_HOPS,
        )
        .unwrap();
        let receipt = post("bob@laptop", "port", "reply");
        assert_eq!(receipt.message.to_agent.as_deref(), Some("claude:waits"));
        let note = receipt.note.expect("the reason");
        let expected = format!("Not delivered to {bob} (not_an_agent:");
        assert!(note.contains(&expected), "{note}");
    }

    #[test]
    fn add_worktree_guarded_supports_zero_copy_devmap_and_sparse_cone() {
        let sandbox = tempfile::tempdir().expect("tempdir");
        let raw_anchor = sandbox.path().join("anchor");
        std::fs::create_dir_all(raw_anchor.join("pkg/api")).expect("mkdir api");
        std::fs::create_dir_all(raw_anchor.join("pkg/other")).expect("mkdir other");
        std::fs::write(raw_anchor.join(".gitignore"), ".devmap/\n.devcouncil/\n")
            .expect("write gitignore");
        std::fs::write(raw_anchor.join("pkg/api/lib.rs"), "pub fn api() {}\n").expect("write api");
        std::fs::write(raw_anchor.join("pkg/other/lib.rs"), "pub fn other() {}\n")
            .expect("write other");

        crate::test_support::git_in(&raw_anchor, &["init", "-q", "-b", "main"]);
        crate::test_support::git_in(&raw_anchor, &["config", "user.name", "Test"]);
        crate::test_support::git_in(&raw_anchor, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&raw_anchor, &["add", "."]);
        crate::test_support::git_in(&raw_anchor, &["commit", "-q", "-m", "add packages"]);
        let repo_dir = std::fs::canonicalize(&raw_anchor).expect("canonicalize anchor");
        crate::test_support::trust_repo(&repo_dir);
        crate::devmap::ensure_state_dir_excluded(&repo_dir);

        let head_run =
            crate::engine::git_cli::git_captured(&repo_dir, &["rev-parse", "HEAD"]).unwrap();
        let head_sha = String::from_utf8_lossy(&head_run.stdout).trim().to_string();
        let scanned = devmap_extract::scan_tree(&repo_dir).expect("scan_tree");
        let db = devmap_query::paths::store_path(&repo_dir);
        std::fs::create_dir_all(db.parent().unwrap()).expect("mkdir codeintel");
        let store = devmap_store::Store::open(&db).expect("open store");
        store.bind_repo_root(&repo_dir).expect("bind repo root");
        drop(store);
        let conn = rusqlite::Connection::open(&db).expect("open sqlite");
        for (idx, (path, raw_hash)) in scanned.file_hashes().into_iter().enumerate() {
            let id = (idx + 1) as i64;
            let lang = devmap_extract::detect_language(std::path::Path::new(path));
            let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity(lang);
            let engine_json =
                serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
                    grammar: lang.to_string(),
                    grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
                })
                .unwrap();
            let extraction_json = serde_json::json!({
                "file_path": path,
                "language": lang,
                "content_hash": raw_hash,
                "parse_outcome": "Clean",
                "symbols": [],
                "imports": [],
                "calls": []
            })
            .to_string();
            conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, path))
                .unwrap();
            conn.execute(
                "INSERT INTO file_payloads
                   (payload_id, file_id, content_hash, language,
                    parse_outcome_json, engine_json, extraction_json,
                    entry_wiring_json, grammar_version, analyzer_version)
                 VALUES (?1, ?1, ?2, ?3, '\"Clean\"', ?4, ?5, '[]', ?6, ?7)",
                (
                    id,
                    raw_hash as i64,
                    lang,
                    &engine_json,
                    &extraction_json,
                    &grammar_ver,
                    &analyzer_ver,
                ),
            )
            .unwrap();
            conn.execute(
                "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
                 VALUES (?1, ?1, 1, NULL)",
                [id],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
             VALUES (1, 0.0, ?1, ?2, ?3)",
            (
                &head_sha,
                r#"{"total_files":2,"total_symbols":0,"total_edges":0,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#,
                repo_dir.to_str().unwrap(),
            ),
        )
        .unwrap();
        crate::test_support::stamp_current_resolver_epoch(&conn);
        drop(conn);

        let repo_str = repo_dir.to_str().expect("repo_str");
        let judged: RefCell<Vec<Vec<String>>> = RefCell::new(Vec::new());
        let gate = |repo: &str, argv: &GateArgv<'_>| {
            judged
                .borrow_mut()
                .push(argv.iter().map(|s| (*s).to_string()).collect());
            guard_argv(repo, argv)
        };

        // The gate judges the command line that runs, which asks a git that
        // knows how (2.48) for relative worktree links.
        let add_argv = |rest: &[&str]| -> Vec<String> {
            let mut argv = vec!["git", "worktree", "add"];
            if crate::engine::worktree::worktree_relative_paths_supported() {
                argv.push("--relative-paths");
            }
            argv.extend(rest);
            argv.into_iter().map(str::to_string).collect()
        };

        // 1. Refuses `.gitpulse/worktrees/...` before invoking the gate.
        let illegal_target = repo_dir.join(".gitpulse/worktrees/illegal");
        let refused = add_worktree_guarded(
            repo_str,
            illegal_target.to_str().expect("illegal"),
            Some("feat/illegal"),
            None,
            false,
            false,
            false,
            crate::engine::worktree::DevmapMode::ZeroCopy,
            None,
            &gate,
        );
        assert!(refused.is_err());
        assert!(judged.borrow().is_empty());

        // 2. Full checkout with `zero_copy_devmap = true` writes `stack_lease.json` without copying `devmap.sqlite`.
        let zc_target = sandbox.path().join("wt-zc");
        let zc_created = add_worktree_guarded(
            repo_str,
            zc_target.to_str().expect("zc"),
            Some("feat/zc"),
            None,
            false,
            false,
            false,
            crate::engine::worktree::DevmapMode::ZeroCopy,
            None,
            &gate,
        )
        .expect("zc add_worktree_guarded");
        assert_eq!(
            judged.borrow()[0],
            add_argv(&["-b", "feat/zc", zc_target.to_str().expect("zc")])
        );
        let zc_wt = std::path::Path::new(&zc_created.output.path);
        crate::test_support::trust_repo(zc_wt);
        assert!(!devmap_query::paths::store_path(zc_wt).exists());
        assert!(devmap_query::paths::stack_lease_path(zc_wt).is_file());

        // 3. Sparse cone checkout judges `--no-checkout` and materializes only `pkg/api`.
        let sparse_target = sandbox.path().join("wt-sparse");
        let sparse_paths = vec!["pkg/api".to_string()];
        let sparse_created = add_worktree_guarded(
            repo_str,
            sparse_target.to_str().expect("sparse"),
            Some("feat/sparse"),
            None,
            false,
            false,
            false,
            crate::engine::worktree::DevmapMode::ZeroCopy,
            Some(&sparse_paths),
            &gate,
        )
        .expect("sparse add_worktree_guarded");
        assert_eq!(
            judged.borrow()[1],
            add_argv(&[
                "--no-checkout",
                "-b",
                "feat/sparse",
                sparse_target.to_str().expect("sparse"),
            ])
        );
        let sp_wt = std::path::Path::new(&sparse_created.output.path);
        crate::test_support::trust_repo(sp_wt);
        assert!(sp_wt.join("pkg/api/lib.rs").is_file());
        assert!(!sp_wt.join("pkg/other/lib.rs").exists());
        assert!(devmap_query::paths::stack_lease_path(sp_wt).is_file());

        // 4. Sparse cone checkout without the lease (`DevmapMode::None`; `Copy`
        //    behaves the same here) still provisions a local CoW `devmap.sqlite`:
        //    the sparse path seeds either way, and only `ZeroCopy` writes
        //    `stack_lease.json` instead.
        let sparse_local_target = sandbox.path().join("wt-sparse-local-devmap");
        let sparse_local_created = add_worktree_guarded(
            repo_str,
            sparse_local_target.to_str().expect("sparse_local"),
            Some("feat/sparse-local"),
            None,
            false,
            false,
            false,
            crate::engine::worktree::DevmapMode::None,
            Some(&sparse_paths),
            &gate,
        )
        .expect("sparse local devmap add_worktree_guarded");
        let sp_local_wt = std::path::Path::new(&sparse_local_created.output.path);
        crate::test_support::trust_repo(sp_local_wt);
        assert!(sp_local_wt.join("pkg/api/lib.rs").is_file());
        assert!(!sp_local_wt.join("pkg/other/lib.rs").exists());
        assert!(
            !devmap_query::paths::stack_lease_path(sp_local_wt).exists(),
            "zero_copy_devmap=false must not write stack_lease.json"
        );
        assert!(
            devmap_query::paths::store_path(sp_local_wt).is_file(),
            "zero_copy_devmap=false with sparse_paths must provision local devmap.sqlite"
        );
        remove_after_its_build([sandbox], sp_local_wt);
    }

    /// Removes a test's folders, the ones `wt` is in and its repository, in that order,
    /// once the build that was started in `wt` is over.
    ///
    /// Dropping them is not enough. The base that zero-copy lanes share is sealed under
    /// `.git`, in folders nobody may write to, and a `TempDir` that cannot be removed
    /// stops where it is and says nothing. Depending on the order the disk lists files in,
    /// that leaves a worktree without its repository. This process still knows it, cannot
    /// place it, and from then on finds no tool in any checkout. Only root is spared.
    fn remove_after_its_build<const N: usize>(
        folders: [tempfile::TempDir; N],
        wt: &std::path::Path,
    ) {
        let _no_build = match crate::devmap::live::quiesce_for_removal(wt.to_str().expect("utf-8"))
        {
            Ok(hold) => hold,
            Err(error) => {
                // Still being written to: left whole, as a worktree the app may not remove.
                let kept = folders.map(tempfile::TempDir::keep);
                panic!("{error}; kept {kept:?}");
            }
        };
        for folder in folders {
            #[cfg(unix)]
            {
                unseal(folder.path());
                folder.close().expect("the folder is removed");
            }
            // Windows keeps a folder while a file in it is open, and after this test one can
            // be. A folder left there does no harm: CI gives each test its own process.
            #[cfg(not(unix))]
            drop(folder);
        }
    }

    /// Gives the owner back the right to change `dir` and every folder in it.
    #[cfg(unix)]
    fn unseal(dir: &std::path::Path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).expect("chmod");
        for entry in std::fs::read_dir(dir).expect("read folder") {
            let entry = entry.expect("read entry");
            // Not through a link: it can lead out of the folder.
            if entry.file_type().expect("file type").is_dir() {
                unseal(&entry.path());
            }
        }
    }

    /// What the Worktrees panel asks for by default: a full checkout whose
    /// DevMap store is CoW-cloned from the main checkout and then built for
    /// this worktree's own tree.
    #[cfg(unix)]
    #[test]
    fn seed_devmap_clones_the_store_and_starts_the_worktrees_own_build() {
        use std::os::unix::fs::PermissionsExt;
        let bin_dir = tempfile::tempdir().expect("tempdir");
        let log = bin_dir.path().join("devmap-argv.log");
        let bin = bin_dir.path().join("devmap");
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\n\
                 printf '%s %s\\n' \"$PWD\" \"$*\" >> '{log}'\n\
                 if [ \"$1\" = status ]; then printf '%s\\n' '{{\"is_fresh\":false,\"schema_outdated\":false}}'; exit 0; fi\n\
                 if [ \"$1\" = build ]; then printf '%s\\n' '{{\"ok\":true}}'; exit 0; fi\n\
                 exit 2\n",
                log = log.display()
            ),
        )
        .expect("write stub");
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let _devmap = crate::devmap::cli::bind_test_binary(bin.to_string_lossy().into_owned());

        let sandbox = tempfile::tempdir().expect("tempdir");
        let anchor_fixture = crate::codeintel::tests::repo_with_one_generation();
        let repo_dir = anchor_fixture.path().to_path_buf();
        crate::test_support::git_in(&repo_dir, &["config", "user.name", "Test"]);
        crate::test_support::git_in(&repo_dir, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&repo_dir, &["add", "src"]);
        crate::test_support::git_in(&repo_dir, &["commit", "-m", "init"]);
        crate::test_support::trust_repo(&repo_dir);

        assert_eq!(
            devmap_mode(None, Some(true)),
            crate::engine::worktree::DevmapMode::Copy
        );
        assert_eq!(
            devmap_mode(Some(true), Some(true)),
            crate::engine::worktree::DevmapMode::ZeroCopy
        );
        assert_eq!(
            devmap_mode(None, None),
            crate::engine::worktree::DevmapMode::None
        );

        let target = sandbox.path().join("wt-seeded");
        let created = add_worktree_guarded(
            repo_dir.to_str().expect("repo"),
            target.to_str().expect("target"),
            Some("feat/seeded"),
            None,
            false,
            false,
            false,
            devmap_mode(None, Some(true)),
            None,
            &|repo, argv| guard_argv(repo, argv),
        )
        .expect("seeded add_worktree_guarded");
        let wt = std::path::Path::new(&created.output.path)
            .canonicalize()
            .expect("canonical worktree");
        assert!(devmap_query::paths::store_path(&wt).is_file());
        assert!(!devmap_query::paths::stack_lease_path(&wt).exists());

        let deadline = std::time::Instant::now()
            + crate::test_support::env::coverage_relaxed(std::time::Duration::from_secs(10));
        loop {
            let seen = std::fs::read_to_string(&log).unwrap_or_default();
            if seen.lines().any(|line| {
                line.split_once(' ').is_some_and(|(cwd, argv)| {
                    std::path::Path::new(cwd).canonicalize().ok().as_deref() == Some(wt.as_path())
                        && argv.split_whitespace().next() == Some("build")
                })
            }) {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "no devmap build was started in {}; devmap saw:\n{seen}",
                wt.display()
            );
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        remove_after_its_build([sandbox, anchor_fixture], &wt);
    }

    #[test]
    fn fork_worktree_guarded_plans_gitpulse_lane_and_refuses_direct_lane_target_on_add() {
        let dir = tempfile::tempdir().expect("temp repo");
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("file.txt"), "base\n").unwrap();
        crate::test_support::git_in(repo, &["add", "file.txt"]);
        crate::test_support::git_in(repo, &["commit", "-m", "init"]);
        crate::test_support::trust_repo(repo);

        // Plain add_worktree_guarded still refuses direct targets inside `.gitpulse/worktrees/`.
        let direct_lane = repo.join(".gitpulse/worktrees/manual");
        let refused = add_worktree_guarded(
            repo.to_str().unwrap(),
            direct_lane.to_str().unwrap(),
            Some("feat/manual"),
            None,
            false,
            false,
            false,
            devmap_mode(None, None),
            None,
            &|r, argv| guard_argv(r, argv),
        );
        assert!(
            refused.is_err(),
            "manual add into .gitpulse/worktrees must stay refused"
        );

        // Forking into an empty target plans inside `.gitpulse/worktrees/`, carries dirty
        // tracked edits and user config, and skips unignored machine state (`.devmap/`,
        // `.devcouncil/ledger.sqlite*`).
        std::fs::write(repo.join("file.txt"), "forked dirty\n").unwrap();
        std::fs::create_dir_all(repo.join(".devcouncil")).unwrap();
        std::fs::write(repo.join(".devcouncil/config.yaml"), "version: 1\n").unwrap();
        std::fs::create_dir_all(repo.join(".devmap/codeintel")).unwrap();
        std::fs::write(repo.join(".devmap/codeintel/devmap.sqlite"), "stub-index").unwrap();
        let forked = fork_worktree_guarded(
            repo.to_str().unwrap(),
            repo.to_str().unwrap(),
            "",
            None,
            false,
            false,
            devmap_mode(None, None),
            &|r, argv| guard_argv(r, argv),
        )
        .expect("fork_worktree_guarded");
        let fork_wt = std::path::Path::new(&forked.output.path);
        let layout = crate::engine::worktree::agent_layout(&forked.output.path)
            .expect("fork target is an agent layout");
        assert!(crate::engine::worktree::is_gitpulse_lane(&layout.kind));
        assert!(forked.output.carried_uncommitted);
        assert_eq!(
            std::fs::read_to_string(fork_wt.join("file.txt")).unwrap(),
            "forked dirty\n"
        );
        assert_eq!(
            std::fs::read_to_string(fork_wt.join(".devcouncil/config.yaml")).unwrap(),
            "version: 1\n"
        );
        assert!(!fork_wt.join(".devcouncil/ledger.sqlite").exists());
        assert!(!fork_wt.join(".devmap").exists());
        let fork_status = crate::engine::git_cli::git_text(
            fork_wt,
            &["status", "--porcelain", "--untracked-files=all"],
        )
        .unwrap();
        let mut fork_entries: Vec<&str> = fork_status.lines().map(str::trim).collect();
        fork_entries.sort_unstable();
        assert_eq!(
            fork_entries,
            vec!["?? .devcouncil/config.yaml", "M file.txt"]
        );
        // Guard ledger writes into `<repo>/.devcouncil/`, while excluded `.gitpulse/worktrees/`
        // keeps main checkout's `git status` clean of the container.
        let status = crate::engine::git_cli::git_text(
            repo,
            &["status", "--porcelain", "--untracked-files=all"],
        )
        .unwrap();
        assert!(status.lines().any(|line| line.trim() == "M file.txt"));
        assert!(
            !status.contains(".gitpulse"),
            "fork worktree container leaked into main checkout status:\n{status}"
        );
    }

    /// The engine hands its gate the words after `git`. A gate given to these
    /// commands is shown the whole line, whichever step is being judged.
    #[test]
    fn every_line_an_added_or_forked_worktree_is_judged_on_names_its_program() {
        let dir = tempfile::tempdir().expect("temp repo");
        let repo = std::fs::canonicalize(dir.path()).unwrap().join("repo");
        std::fs::create_dir_all(repo.join("pkg/api")).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main", "."]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Tester"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("pkg/api/lib.rs"), "base\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "."]);
        crate::test_support::git_in(&repo, &["commit", "-m", "init"]);
        crate::test_support::trust_repo(&repo);
        let repo_s = repo.to_str().unwrap();

        let judged = std::sync::Mutex::new(Vec::<Vec<String>>::new());
        let gate = |_: &str, argv: &GateArgv<'_>| {
            judged
                .lock()
                .unwrap()
                .push(argv.iter().map(|word| word.to_string()).collect());
            // What the gate is shown is the question here, not what it answers.
            Ok(crate::harness::PolicyVerdict::from_decision(
                &argv.full().join(" "),
                crate::harness::protocol::RawDecision {
                    action: "allow".into(),
                    ..Default::default()
                },
            ))
        };
        let sparse = repo.with_file_name("sparse");
        add_worktree_guarded(
            repo_s,
            sparse.to_str().unwrap(),
            Some("feat/sparse"),
            None,
            false,
            false,
            false,
            devmap_mode(None, None),
            Some(&["pkg/api".to_string()]),
            &gate,
        )
        .expect("sparse worktree");
        let sparse_steps = std::mem::take(&mut *judged.lock().unwrap());
        fork_worktree_guarded(
            repo_s,
            repo_s,
            "",
            None,
            false,
            false,
            devmap_mode(None, None),
            &gate,
        )
        .expect("forked worktree");
        let fork_steps = std::mem::take(&mut *judged.lock().unwrap());

        assert!(sparse_steps.len() > 1, "{sparse_steps:?}");
        assert!(!fork_steps.is_empty());
        for line in sparse_steps.iter().chain(&fork_steps) {
            assert_eq!(line[0], "git", "{line:?}");
        }
    }

    #[test]
    fn worktree_merge_batch_guarded_lands_clean_lanes_and_isolates_conflicts() {
        let dir = tempfile::tempdir().expect("temp repo");
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("shared.txt"), "base\n").unwrap();
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
        )
        .unwrap();
        crate::test_support::git_in(repo, &["add", "shared.txt", ".waylode/ci.toml"]);
        crate::test_support::git_in(repo, &["commit", "-m", "init"]);
        let base_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Create two clean lanes and one conflicting lane.
        crate::test_support::git_in(repo, &["checkout", "-q", "-b", "lane/a", &base_oid]);
        std::fs::write(repo.join("a.txt"), "from-a\n").unwrap();
        crate::test_support::git_in(repo, &["add", "a.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "lane a"]);
        let oid_a = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(repo, &["checkout", "-q", "-b", "lane/conflict", &base_oid]);
        std::fs::write(repo.join("shared.txt"), "conflict-branch\n").unwrap();
        crate::test_support::git_in(repo, &["add", "shared.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "conflict branch"]);
        let oid_conflict = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(repo, &["checkout", "-q", "-b", "lane/b", &base_oid]);
        std::fs::write(repo.join("b.txt"), "from-b\n").unwrap();
        crate::test_support::git_in(repo, &["add", "b.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "lane b"]);
        let oid_b = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("shared.txt"), "conflict-main\n").unwrap();
        crate::test_support::git_in(repo, &["add", "shared.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "advance main"]);
        crate::test_support::trust_repo(repo);

        let workbench = crate::workbench::WorkbenchState::default();
        let res = worktree_merge_batch_guarded(
            &workbench,
            repo.to_str().unwrap(),
            Some("main"),
            &[
                WorktreeMergeBatchLane {
                    worktree_path: None,
                    branch: "lane/a".to_string(),
                    source_oid: Some(oid_a),
                    squash: Some(true),
                    commit_message: None,
                    hot_files: None,
                    verify_in_scratch: None,
                },
                WorktreeMergeBatchLane {
                    worktree_path: None,
                    branch: "lane/conflict".to_string(),
                    source_oid: Some(oid_conflict),
                    squash: Some(true),
                    commit_message: None,
                    hot_files: None,
                    verify_in_scratch: None,
                },
                WorktreeMergeBatchLane {
                    worktree_path: None,
                    branch: "lane/b".to_string(),
                    source_oid: Some(oid_b),
                    squash: Some(true),
                    commit_message: None,
                    hot_files: None,
                    verify_in_scratch: None,
                },
            ],
            false,
            &|r, argv| guard_argv(r, argv),
        )
        .expect("worktree_merge_batch_guarded");

        assert_eq!(res.target_branch, "main");
        assert_eq!(res.outcomes.len(), 3);
        assert!(
            res.outcomes[0].ok,
            "lane a should land: {:?}",
            res.outcomes[0]
        );
        assert!(!res.outcomes[1].ok);
        assert_eq!(res.outcomes[1].error_code.as_deref(), Some("conflict"));
        assert!(res.outcomes[1]
            .conflict_paths
            .contains(&"shared.txt".to_string()));
        let expected_proposal_ref = crate::engine::land_proposals::proposal_ref_name(
            "main",
            res.outcomes[1].source_oid.as_deref().unwrap(),
        )
        .expect("proposal ref name");
        assert_eq!(
            res.outcomes[1].proposal_ref.as_deref(),
            Some(expected_proposal_ref.as_str()),
            "conflicting lane must propagate parked proposal_ref"
        );
        assert!(res.outcomes[0].proposal_ref.is_none());
        assert!(res.outcomes[2].proposal_ref.is_none());
        assert!(
            res.outcomes[2].ok,
            "lane b should land: {:?}",
            res.outcomes[2]
        );
        assert_ne!(res.before_oid, res.after_oid);
        assert_eq!(
            crate::engine::git_cli::git_text(repo, &["show", "main:a.txt"])
                .unwrap()
                .trim(),
            "from-a"
        );
        assert_eq!(
            crate::engine::git_cli::git_text(repo, &["show", "main:b.txt"])
                .unwrap()
                .trim(),
            "from-b"
        );
    }

    /// A landed lane is retired whole or kept whole. Its branch delete used to
    /// be judged only after its worktree was gone.
    #[test]
    fn a_landed_lane_keeps_its_worktree_when_its_branch_may_not_be_deleted() {
        use crate::test_support::git_in;
        let dir = tempfile::tempdir().expect("temp repo");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        git_in(&repo, &["init", "-b", "main", "."]);
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "replace_auto = true\n[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n\
             [land_queue]\nprotected_branches = [\"release/*\"]\n",
        )
        .unwrap();
        git_in(&repo, &["add", "."]);
        git_in(&repo, &["commit", "-q", "-m", "init"]);
        crate::test_support::trust_repo(&repo);

        let lane = |branch: &str, file: &str| {
            let path = dir.path().join(file);
            let text = path.to_str().unwrap().to_string();
            git_in(&repo, &["worktree", "add", "-q", "-b", branch, &text]);
            std::fs::write(path.join(file), "x\n").unwrap();
            git_in(&path, &["add", "."]);
            git_in(&path, &["commit", "-q", "-m", branch]);
            crate::test_support::trust_repo(&path);
            WorktreeMergeBatchLane {
                worktree_path: Some(text),
                branch: branch.to_string(),
                source_oid: None,
                squash: Some(true),
                commit_message: None,
                hot_files: None,
                verify_in_scratch: None,
            }
        };
        let lanes = [lane("release/9", "held"), lane("feat/lane", "free")];
        let res = worktree_merge_batch_guarded(
            &crate::workbench::WorkbenchState::default(),
            repo.to_str().unwrap(),
            Some("main"),
            &lanes,
            true,
            &|r, argv| guard_argv(r, argv),
        )
        .expect("worktree_merge_batch_guarded");

        let [held, free] = res.outcomes.as_slice() else {
            panic!("two lanes, got {:?}", res.outcomes);
        };
        assert!(held.ok && free.ok, "both land: {held:?} {free:?}");
        assert!(!held.worktree_removed && !held.branch_deleted, "{held:?}");
        assert!(dir.path().join("held").is_dir());
        let why = held.removal_error.as_deref().unwrap_or_default();
        assert!(
            why.contains("were kept") && why.contains("protected_branches"),
            "{why}"
        );
        assert!(free.worktree_removed && free.branch_deleted, "{free:?}");
        assert!(!dir.path().join("free").exists());
    }

    #[test]
    fn worktree_merge_batch_guarded_refuses_reverted_lane_and_keeps_branch() {
        let dir = tempfile::tempdir().expect("temp repo");
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
        )
        .unwrap();
        crate::test_support::git_in(repo, &["add", "base.txt", ".waylode/ci.toml"]);
        crate::test_support::git_in(repo, &["commit", "-m", "init"]);
        let base_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(repo, &["checkout", "-q", "-b", "lane/reverted", &base_oid]);
        std::fs::write(repo.join("feat.txt"), "reverted feature\n").unwrap();
        crate::test_support::git_in(repo, &["add", "feat.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "add feat"]);
        let source_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        crate::test_support::git_in(repo, &["checkout", "-q", "main"]);
        crate::test_support::trust_repo(repo);

        let workbench = crate::workbench::WorkbenchState::default();
        let lane = WorktreeMergeBatchLane {
            worktree_path: None,
            branch: "lane/reverted".to_string(),
            source_oid: Some(source_oid.clone()),
            squash: Some(true),
            commit_message: None,
            hot_files: None,
            verify_in_scratch: None,
        };

        // First land succeeds without removing the branch.
        let first = worktree_merge_batch_guarded(
            &workbench,
            repo.to_str().unwrap(),
            Some("main"),
            std::slice::from_ref(&lane),
            false,
            &|r, argv| guard_argv(r, argv),
        )
        .expect("initial land");
        assert!(first.outcomes[0].ok);
        let landed_oid = first.outcomes[0]
            .landed_oid
            .clone()
            .expect("landed_oid recorded");

        // Revert the landed commit on main.
        crate::test_support::git_in(repo, &["revert", "--no-edit", &landed_oid]);
        let revert_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Retrying the batch with remove_worktrees = true MUST refuse and preserve the branch.
        let retry = worktree_merge_batch_guarded(
            &workbench,
            repo.to_str().unwrap(),
            Some("main"),
            std::slice::from_ref(&lane),
            true,
            &|r, argv| guard_argv(r, argv),
        )
        .expect("retry returns isolated outcome");
        assert_eq!(retry.outcomes.len(), 1);
        let out = &retry.outcomes[0];
        assert!(!out.ok, "reverted lane must be refused: {out:?}");
        assert_eq!(out.error_code.as_deref(), Some("refused"));
        assert!(!out.branch_deleted);
        let err_msg = out.error.as_deref().unwrap_or("");
        assert!(
            err_msg.contains("AlreadyLanded") && err_msg.contains(&revert_oid),
            "error must name AlreadyLanded and reverted_by SHA ({revert_oid}): {err_msg}"
        );
        assert!(
            crate::engine::git_cli::git_text(
                repo,
                &["rev-parse", "--verify", "refs/heads/lane/reverted"]
            )
            .is_ok(),
            "branch lane/reverted must still exist"
        );
    }

    #[test]
    fn worktree_merge_batch_guarded_removes_only_the_worktree_of_the_landed_branch() {
        use crate::test_support::git_in;
        use std::path::Path;
        let dir = crate::test_support::git_repo();
        let repo = dir.path();
        let root = repo.to_str().unwrap();
        git_in(repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        // Checked out, as `git branch -d` only deletes what is merged into HEAD.
        git_in(repo, &["checkout", "-q", "-b", "scratch/target"]);
        let lanes = tempfile::tempdir().unwrap();
        let add = |branch: &str| {
            let path = lanes.path().join(branch);
            let text = path.to_str().unwrap().to_string();
            git_in(repo, &["worktree", "add", "-q", "-b", branch, &text]);
            text
        };
        let landed = add("landed");
        std::fs::write(Path::new(&landed).join("landed.txt"), "x").unwrap();
        git_in(Path::new(&landed), &["add", "landed.txt"]);
        git_in(Path::new(&landed), &["commit", "-q", "-m", "landed"]);
        let other = add("other");

        let workbench = crate::workbench::WorkbenchState::default();
        // The lane's own worktree last: only that call may remove anything.
        for (path, removed) in [(&other, false), (&landed, true)] {
            let lane = WorktreeMergeBatchLane {
                worktree_path: Some(path.clone()),
                branch: "landed".to_string(),
                source_oid: None,
                squash: None,
                commit_message: None,
                hot_files: None,
                verify_in_scratch: Some(false),
            };
            let res = worktree_merge_batch_guarded(
                &workbench,
                root,
                Some("scratch/target"),
                std::slice::from_ref(&lane),
                true,
                &|r, argv| guard_argv(r, argv),
            )
            .expect("batch");
            let out = &res.outcomes[0];
            assert!(out.ok, "{out:?}");
            assert_eq!(out.worktree_removed, removed, "{out:?}");
            assert_eq!(out.branch_deleted, removed, "{out:?}");
            assert_eq!(Path::new(path).is_dir(), !removed, "{out:?}");
            if !removed {
                let why = out.removal_error.as_deref().unwrap_or("");
                assert!(why.contains("is on other"), "{out:?}");
            }
        }
    }

    /// The worktree was free when the landing began. A program that is started in it
    /// afterwards used to lose its folder, and what git ignores in there with it.
    #[cfg(unix)]
    #[test]
    fn a_landed_worktree_that_is_in_use_by_now_is_kept() {
        use crate::procguard::LockedSpawn as _;
        use crate::test_support::git_in;
        let dir = crate::test_support::git_repo();
        let repo = dir.path();
        let root = repo.to_str().unwrap();
        git_in(repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        git_in(repo, &["checkout", "-q", "-b", "scratch/target"]);
        std::fs::write(repo.join(".git/info/exclude"), "kept.log\n").unwrap();
        let lanes = tempfile::tempdir().unwrap();
        let at = lanes.path().join("landed");
        let path = at.to_str().unwrap().to_string();
        git_in(repo, &["worktree", "add", "-q", "-b", "landed", &path]);
        std::fs::write(at.join("landed.txt"), "x").unwrap();
        git_in(&at, &["add", "landed.txt"]);
        git_in(&at, &["commit", "-q", "-m", "landed"]);
        std::fs::write(at.join("kept.log"), "only here").unwrap();

        let workbench = crate::workbench::WorkbenchState::default();
        let lane = WorktreeMergeBatchLane {
            worktree_path: Some(path),
            branch: "landed".to_string(),
            source_oid: None,
            squash: None,
            commit_message: None,
            hot_files: None,
            verify_in_scratch: Some(false),
        };
        // Works in the worktree from the last question before its removal on, until
        // its input closes.
        let program = std::cell::RefCell::new(None);
        let land = |start: bool| {
            let res = worktree_merge_batch_guarded(
                &workbench,
                root,
                Some("scratch/target"),
                std::slice::from_ref(&lane),
                true,
                &|r, argv| {
                    let removes = argv.windows(2).any(|two| two == ["worktree", "remove"]);
                    if start && removes {
                        let child = std::process::Command::new("cat")
                            .current_dir(&at)
                            .stdin(std::process::Stdio::piped())
                            .stdout(std::process::Stdio::null())
                            .spawn_locked()
                            .unwrap();
                        *program.borrow_mut() = Some(child);
                    }
                    guard_argv(r, argv)
                },
            );
            res.expect("batch").outcomes.remove(0)
        };
        let out = land(true);
        assert!(out.ok, "{out:?}");
        let mut child = program.take().expect("it was started");
        assert!(!out.worktree_removed && !out.branch_deleted, "{out:?}");
        let why = out.removal_error.as_deref().unwrap_or("");
        assert!(why.contains("still using this worktree"), "{out:?}");
        let log = std::fs::read_to_string(at.join("kept.log")).unwrap();
        assert_eq!(log, "only here");

        drop(child.stdin.take());
        child.wait().unwrap();
        let out = land(false);
        assert!(out.worktree_removed && out.branch_deleted, "{out:?}");
    }

    /// The same for a merge of one worktree, whose check can run for minutes.
    #[cfg(unix)]
    #[test]
    fn a_merged_worktree_that_is_in_use_by_now_is_kept() {
        // `cat` stays until its input closes, which is after the merge.
        let (out, kept) = merge_a_lane_where_a_program_starts("cat", &[]);
        assert!(out.merged, "{out:?}");
        assert!(!out.worktree_removed && !out.branch_deleted, "{out:?}");
        let why = out.removal_error.as_deref().unwrap_or("");
        assert!(why.contains("still using this worktree"), "{out:?}");
        assert!(kept);
    }

    /// A program that is over in a moment does not leave the merged worktree behind.
    #[cfg(unix)]
    #[test]
    fn a_merged_worktree_goes_once_a_short_program_in_it_is_over() {
        // Outlasts the merge, but not the second that the removal waits.
        let (out, kept) = merge_a_lane_where_a_program_starts("sleep", &["0.8"]);
        assert!(out.merged && out.worktree_removed, "{out:?}");
        assert!(!kept);
    }

    /// Merges a lane in which `program` starts as soon as the first step is
    /// judged. Answers with the result and whether the lane is still there.
    #[cfg(unix)]
    fn merge_a_lane_where_a_program_starts(
        program: &str,
        args: &[&str],
    ) -> (crate::engine::worktree::MergeTeardownResult, bool) {
        use crate::procguard::LockedSpawn as _;
        use crate::test_support::git_in;
        let dir = crate::test_support::git_repo();
        let repo = dir.path();
        git_in(repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        git_in(repo, &["checkout", "-q", "-b", "scratch/target"]);
        let lanes = tempfile::tempdir().unwrap();
        let at = lanes.path().join("lane");
        let path = at.to_str().unwrap();
        git_in(repo, &["worktree", "add", "-q", "-b", "lane", path]);
        git_in(&at, &["commit", "-q", "--allow-empty", "-m", "work"]);

        let running = std::cell::RefCell::new(None);
        let merged = merge_teardown_guarded(
            &crate::workbench::WorkbenchState::default(),
            repo.to_str().unwrap(),
            path,
            Some("scratch/target"),
            false,
            None,
            false,
            None,
            &|r, argv| {
                running.borrow_mut().get_or_insert_with(|| {
                    std::process::Command::new(program)
                        .args(args)
                        .current_dir(&at)
                        .stdin(std::process::Stdio::piped())
                        .stdout(std::process::Stdio::null())
                        .spawn_locked()
                        .unwrap()
                });
                guard_argv(r, argv)
            },
        );
        let out = merged.unwrap().output;
        let mut child = running.take().expect("it was started");
        drop(child.stdin.take());
        child.wait().unwrap();
        let kept = at.is_dir();
        (out, kept)
    }

    /// A lane that landed and was kept is merged once more. Nothing is left to
    /// merge, and what is said is why the lane is still there.
    #[cfg(unix)]
    #[test]
    fn merging_a_landed_lane_again_says_why_it_is_kept() {
        use crate::procguard::LockedSpawn as _;
        let kept_because = |again: Guarded<crate::engine::worktree::MergeTeardownResult>| {
            let out = again.output;
            assert!(out.merged && !out.worktree_removed, "{out:?}");
            assert!(!out.branch_deleted, "{out:?}");
            (again.policy.detail_code, out.removal_error.unwrap())
        };

        // A program starts in it after the first look and before the removal.
        let running = std::cell::RefCell::new(None);
        let again = merge_a_landed_lane_again("lane", &|at, r, argv| {
            running.borrow_mut().get_or_insert_with(|| {
                std::process::Command::new("cat")
                    .current_dir(at)
                    .stdin(std::process::Stdio::piped())
                    .stdout(std::process::Stdio::null())
                    .spawn_locked()
                    .unwrap()
            });
            guard_argv(r, argv)
        });
        let mut child = running.take().expect("the removal was judged");
        drop(child.stdin.take());
        child.wait().unwrap();
        let (_, why) = kept_because(again);
        assert!(why.contains("still using this worktree"), "{why}");

        // Its branch is always kept, so the gate is asked about nothing.
        let again = merge_a_landed_lane_again("archive/lane", &|_, _, argv| {
            panic!("nothing was to be judged: {argv:?}")
        });
        let (code, why) = kept_because(again);
        assert_eq!(code, "no_mutation");
        assert!(why.contains("always keeps archive/"), "{why}");

        // The gate refuses the removal, or cannot judge it. Only the first is a block.
        use crate::harness::{PolicyStatus, PolicyVerdict};
        let fault = |status, said: &str| PolicyVerdict {
            status,
            reason: said.into(),
            detail: said.into(),
            detail_code: "timeout".into(),
            ..no_git_verdict()
        };
        let refusal = fault(PolicyStatus::Blocked, "no removals today").refusal();
        let failure = fault(PolicyStatus::Unchecked, "it took too long").gate_failure();
        for (text, status, code) in [
            (&refusal, PolicyStatus::Blocked, "step_refused"),
            (&failure, PolicyStatus::Unchecked, "step_not_judged"),
        ] {
            let again = merge_a_landed_lane_again("lane", &|_, _, _| Err(text.clone()));
            let policy = again.policy.clone();
            assert_eq!(policy.status, status);
            assert!(policy.target.starts_with("git worktree remove"));
            assert!(policy.reason == *text || policy.detail == *text);
            let (said, why) = kept_because(again);
            assert_eq!(said, code);
            assert!(why.contains(text.as_str()), "{why}");
        }
    }

    /// Merges a lane on `branch` whose worktree is kept, and then a second time, for
    /// which `judge` gets the lane's folder too.
    #[cfg(unix)]
    fn merge_a_landed_lane_again(
        branch: &str,
        judge: &dyn Fn(
            &std::path::Path,
            &str,
            &GateArgv<'_>,
        ) -> Result<crate::harness::PolicyVerdict, String>,
    ) -> Guarded<crate::engine::worktree::MergeTeardownResult> {
        use crate::test_support::git_in;
        let dir = crate::test_support::git_repo();
        let repo = dir.path();
        git_in(repo, &["commit", "-q", "--allow-empty", "-m", "base"]);
        git_in(repo, &["checkout", "-q", "-b", "scratch/target"]);
        let lanes = tempfile::tempdir().unwrap();
        let at = lanes.path().join("lane");
        let path = at.to_str().unwrap();
        git_in(repo, &["worktree", "add", "-q", "-b", branch, path]);
        git_in(&at, &["commit", "-q", "--allow-empty", "-m", "work"]);
        let merge = |judge: WorktreeGate<'_>| {
            merge_teardown_guarded(
                &crate::workbench::WorkbenchState::default(),
                repo.to_str().unwrap(),
                path,
                Some("scratch/target"),
                false,
                None,
                false,
                None,
                judge,
            )
            .unwrap()
        };
        let first = merge(&|r, argv| {
            if argv.starts_with(&["worktree", "remove"]) {
                return Err("kept for now".to_string());
            }
            guard_argv(r, argv)
        });
        assert!(!first.output.already_landed, "{:?}", first.output);
        assert!(at.is_dir());
        let again = merge(&|r, argv| judge(&at, r, argv));
        assert!(again.output.already_landed, "{:?}", again.output);
        assert!(at.is_dir());
        again
    }

    #[test]
    fn worktree_merge_batch_guarded_defaults_verify_in_scratch_true_and_refuses_unverified_on_main()
    {
        let dir = tempfile::tempdir().expect("temp repo");
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        crate::test_support::git_in(repo, &["add", "base.txt"]);
        crate::test_support::git_in(repo, &["commit", "-m", "init"]);
        let base_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(repo, &["branch", "scratch/opt-out", &base_oid]);
        crate::test_support::git_in(
            repo,
            &["checkout", "-q", "-b", "lane/unverified", &base_oid],
        );
        std::fs::write(repo.join("u.txt"), "u\n").unwrap();
        crate::test_support::git_in(repo, &["add", "u.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "lane u"]);
        let source_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        crate::test_support::git_in(repo, &["checkout", "-q", "main"]);
        crate::test_support::trust_repo(repo);

        let workbench = crate::workbench::WorkbenchState::default();

        // 1. Omitted verify_in_scratch defaults to true -> fails closed without CI manifests.
        let omitted_res = worktree_merge_batch_guarded(
            &workbench,
            repo.to_str().unwrap(),
            Some("main"),
            &[WorktreeMergeBatchLane {
                worktree_path: None,
                branch: "lane/unverified".to_string(),
                source_oid: Some(source_oid.clone()),
                squash: Some(true),
                commit_message: None,
                hot_files: None,
                verify_in_scratch: None,
            }],
            false,
            &|r, argv| guard_argv(r, argv),
        )
        .expect("batch returns isolated outcome");
        assert!(!omitted_res.outcomes[0].ok);
        assert_eq!(omitted_res.before_oid, omitted_res.after_oid);

        // 2. Explicit verify_in_scratch: Some(false) on protected `main` is refused.
        let explicit_false_res = worktree_merge_batch_guarded(
            &workbench,
            repo.to_str().unwrap(),
            Some("main"),
            &[WorktreeMergeBatchLane {
                worktree_path: None,
                branch: "lane/unverified".to_string(),
                source_oid: Some(source_oid.clone()),
                squash: Some(true),
                commit_message: None,
                hot_files: None,
                verify_in_scratch: Some(false),
            }],
            false,
            &|r, argv| guard_argv(r, argv),
        )
        .expect("batch returns isolated outcome");
        assert!(!explicit_false_res.outcomes[0].ok);
        assert_eq!(
            explicit_false_res.outcomes[0].error_code.as_deref(),
            Some("rejected")
        );
        assert_eq!(explicit_false_res.before_oid, explicit_false_res.after_oid);

        // 3. Explicit verify_in_scratch: Some(false) on a non-protected branch lands cleanly.
        let opt_out_res = worktree_merge_batch_guarded(
            &workbench,
            repo.to_str().unwrap(),
            Some("scratch/opt-out"),
            &[WorktreeMergeBatchLane {
                worktree_path: None,
                branch: "lane/unverified".to_string(),
                source_oid: Some(source_oid),
                squash: Some(true),
                commit_message: None,
                hot_files: None,
                verify_in_scratch: Some(false),
            }],
            false,
            &|r, argv| guard_argv(r, argv),
        )
        .expect("explicit opt-out on non-protected branch lands");
        assert_eq!(opt_out_res.outcomes.len(), 1);
        assert!(
            opt_out_res.outcomes[0].ok,
            "explicit verify_in_scratch=false on non-protected branch must land: {:?}",
            opt_out_res.outcomes[0]
        );
    }

    #[test]
    fn cmd_worktree_merge_queue_plan_degrades_cleanly_without_devmap_and_leaves_refs_unchanged() {
        let dir = tempfile::tempdir().expect("temp repo");
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        crate::test_support::git_in(repo, &["add", "base.txt"]);
        crate::test_support::git_in(repo, &["commit", "-m", "init"]);

        crate::test_support::git_in(repo, &["checkout", "-q", "-b", "lane/one"]);
        std::fs::write(repo.join("one.txt"), "1\n").unwrap();
        crate::test_support::git_in(repo, &["add", "one.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "one"]);

        crate::test_support::git_in(repo, &["checkout", "-q", "main"]);
        crate::test_support::git_in(repo, &["checkout", "-q", "-b", "lane/two"]);
        std::fs::write(repo.join("two.txt"), "2\n").unwrap();
        crate::test_support::git_in(repo, &["add", "two.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "two"]);
        crate::test_support::git_in(repo, &["checkout", "-q", "main"]);
        crate::test_support::trust_repo(repo);

        let refs_before = crate::engine::git_cli::git_text(repo, &["for-each-ref"]).unwrap();
        let report = tauri::async_runtime::block_on(cmd_worktree_merge_queue_plan(
            repo.to_str().unwrap().to_string(),
            Some("main".to_string()),
            vec!["lane/one".to_string(), "lane/two".to_string()],
            None,
        ))
        .expect("cmd_worktree_merge_queue_plan");
        let refs_after = crate::engine::git_cli::git_text(repo, &["for-each-ref"]).unwrap();

        assert_eq!(refs_before, refs_after, "planning must be read-only");
        assert_eq!(report.status, "degraded");
        assert_eq!(report.targets_requested, 2);
        assert!(report
            .degraded_reason
            .as_deref()
            .unwrap_or_default()
            .contains("DevMap SQLite store is missing"));
        assert!(report.has_conflicts.is_none());
    }

    #[test]
    fn worktree_merge_batch_auto_restack_cascades_clean_stack_and_removes_parent_worktree() {
        let dir = tempfile::tempdir().expect("temp repo");
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
        )
        .unwrap();
        crate::test_support::git_in(repo, &["add", "base.txt", ".waylode/ci.toml"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "init"]);

        // Create parent branch in a linked worktree so remove_worktrees=true tears it down.
        let parent_wt = dir.path().join("wt-parent");
        crate::test_support::git_in(
            repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/parent",
                parent_wt.to_str().unwrap(),
                "main",
            ],
        );
        std::fs::write(parent_wt.join("parent.txt"), "parent\n").unwrap();
        crate::test_support::git_in(&parent_wt, &["add", "parent.txt"]);
        crate::test_support::git_in(&parent_wt, &["commit", "-q", "-m", "parent commit"]);
        let parent_oid = crate::engine::git_cli::git_text(&parent_wt, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Stack child -> grandchild on top of feat/parent.
        crate::test_support::git_in(repo, &["checkout", "-q", "-b", "feat/child", "feat/parent"]);
        std::fs::write(repo.join("child.txt"), "child\n").unwrap();
        crate::test_support::git_in(repo, &["add", "child.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "child commit"]);

        crate::test_support::git_in(
            repo,
            &["checkout", "-q", "-b", "feat/grandchild", "feat/child"],
        );
        std::fs::write(repo.join("grandchild.txt"), "grandchild\n").unwrap();
        crate::test_support::git_in(repo, &["add", "grandchild.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "grandchild commit"]);
        crate::test_support::git_in(repo, &["checkout", "-q", "main"]);

        // Advance main slightly so squash landing produces a distinct new tip.
        std::fs::write(repo.join("main-extra.txt"), "extra\n").unwrap();
        crate::test_support::git_in(repo, &["add", "main-extra.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "main extra"]);

        crate::test_support::trust_repo(repo);
        crate::test_support::trust_repo(&parent_wt);

        let workbench = crate::workbench::WorkbenchState::default();
        let res = worktree_merge_batch_guarded_with_mode(
            &workbench,
            repo.to_str().unwrap(),
            Some("main"),
            &[WorktreeMergeBatchLane {
                worktree_path: Some(parent_wt.to_string_lossy().to_string()),
                branch: "feat/parent".to_string(),
                source_oid: Some(parent_oid),
                squash: Some(true),
                commit_message: Some("land feat/parent".to_string()),
                hot_files: None,
                verify_in_scratch: Some(true),
            }],
            true,
            &|| Ok(crate::engine::land_queue::PostLandRestackMode::Auto),
            &|r, argv| guard_argv(r, argv),
        )
        .expect("auto restack batch land");

        assert_eq!(res.outcomes.iter().filter(|o| o.ok).count(), 1);
        assert_eq!(res.post_land_restack_mode, "auto");
        assert!(
            !parent_wt.exists(),
            "parent worktree should be removed after landing and restacking"
        );
        assert_eq!(res.outcomes.len(), 1);
        assert!(res.outcomes[0].ok);
        assert!(res.outcomes[0].cas_attempts >= 1);

        // Verify telemetry serialization on WorktreeMergeBatchResult.
        let json = serde_json::to_value(&res).expect("serialize batch result");
        assert!(json["outcomes"][0]["speculative_train_hits"].is_u64());
        assert!(json["outcomes"][0]["train_invalidations"].is_u64());
        assert!(json["outcomes"][0]["bisection_steps"].is_u64());
        assert!(json["outcomes"][0]["bisection_depth"].is_u64());
        assert!(json["outcomes"][0]["tree_verify_cache_hits"].is_u64());
        assert!(json["outcomes"][0]["cas_attempts"].is_u64());
        assert!(json["effective_speculative_depth"].is_u64());

        // Topological cascade: feat/child first, then feat/grandchild.
        assert_eq!(res.restack_steps.len(), 2, "{:?}", res.restack_steps);
        assert_eq!(res.restack_steps[0].branch, "feat/child");
        assert_eq!(res.restack_steps[0].status, RestackStatus::Restacked);
        assert_eq!(res.restack_steps[1].branch, "feat/grandchild");
        assert_eq!(res.restack_steps[1].status, RestackStatus::Restacked);
        assert!(res.restack_id.is_some(), "it can be undone");

        let new_main = crate::engine::git_cli::git_text(repo, &["rev-parse", "main"])
            .unwrap()
            .trim()
            .to_string();
        let child_parent = crate::engine::git_cli::git_text(repo, &["rev-parse", "feat/child^"])
            .unwrap()
            .trim()
            .to_string();
        let child_tip = crate::engine::git_cli::git_text(repo, &["rev-parse", "feat/child"])
            .unwrap()
            .trim()
            .to_string();
        let grandchild_parent =
            crate::engine::git_cli::git_text(repo, &["rev-parse", "feat/grandchild^"])
                .unwrap()
                .trim()
                .to_string();
        assert_eq!(child_parent, new_main);
        assert_eq!(grandchild_parent, child_tip);
    }

    #[test]
    fn only_the_main_window_restacks_after_a_landing_without_asking() {
        use crate::engine::land_queue::PostLandRestackMode::{Auto, Off, Suggest};
        for (chosen, from_popout) in [(Auto, Suggest), (Suggest, Suggest), (Off, Off)] {
            assert_eq!(restack_mode_for(true, chosen), chosen);
            assert_eq!(restack_mode_for(false, chosen), from_popout);
        }
        // Nothing in a popout shows a plan, asks about it, or offers the undo.
        let popout = include_str!("../../capabilities/popout.json");
        for command in [
            "restack",
            "plan-restack",
            "restack-unavailable",
            "post-land-restacks",
            "undo-post-land-restack",
            "acknowledge-post-land-restack",
            "set-post-land-restack",
            "set-auto-resolve-conflicts",
            // Undoing a whole operation takes every branch back, a restack included.
            "list-op-snapshots",
            "undo-op-snapshot",
        ] {
            let allowed = popout.contains(&format!("\"allow-cmd-{command}\""));
            assert!(!allowed, "a popout may call {command}");
        }
    }

    #[test]
    fn worktree_merge_batch_suggest_mode_preserves_fork_point_and_reports_pending_restack() {
        let dir = tempfile::tempdir().expect("temp repo");
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
        )
        .unwrap();
        crate::test_support::git_in(repo, &["add", "base.txt", ".waylode/ci.toml"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "init"]);

        crate::test_support::git_in(repo, &["checkout", "-q", "-b", "feat/parent"]);
        std::fs::write(repo.join("parent.txt"), "parent\n").unwrap();
        crate::test_support::git_in(repo, &["add", "parent.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "parent commit"]);
        let parent_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        crate::test_support::git_in(repo, &["checkout", "-q", "-b", "feat/child", "feat/parent"]);
        std::fs::write(repo.join("child.txt"), "child\n").unwrap();
        crate::test_support::git_in(repo, &["add", "child.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "child commit"]);
        let child_oid_before = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        crate::test_support::git_in(repo, &["checkout", "-q", "main"]);
        crate::test_support::trust_repo(repo);

        let workbench = crate::workbench::WorkbenchState::default();
        let res = worktree_merge_batch_guarded_with_mode(
            &workbench,
            repo.to_str().unwrap(),
            Some("main"),
            &[WorktreeMergeBatchLane {
                worktree_path: None,
                branch: "feat/parent".to_string(),
                source_oid: Some(parent_oid.clone()),
                squash: Some(true),
                commit_message: None,
                hot_files: None,
                verify_in_scratch: Some(true),
            }],
            true,
            &|| Ok(crate::engine::land_queue::PostLandRestackMode::Suggest),
            &|r, argv| guard_argv(r, argv),
        )
        .expect("suggest mode batch land");

        assert_eq!(res.outcomes.iter().filter(|o| o.ok).count(), 1);
        assert_eq!(res.post_land_restack_mode, "suggest");
        assert_eq!(res.restack_steps.len(), 1);
        assert_eq!(res.restack_steps[0].branch, "feat/child");
        assert_eq!(res.restack_steps[0].status, RestackStatus::Suggested);
        assert_eq!(res.restack_steps[0].onto, "main");
        assert_eq!(res.restack_steps[0].fork_point, parent_oid);

        // Child tip must remain untouched in suggest mode.
        let child_oid_after = crate::engine::git_cli::git_text(repo, &["rev-parse", "feat/child"])
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(child_oid_after, child_oid_before);

        // Stack metadata must preserve parent="main" and fork_point=parent_oid.
        let meta = crate::engine::GitWriter::read_stack_metadata(repo).expect("stack metadata");
        let child_meta = meta
            .get("feat/child")
            .expect("feat/child metadata persisted");
        assert_eq!(child_meta.parent_branch, "main");
        assert_eq!(child_meta.base_oid.as_deref(), Some(parent_oid.as_str()));
    }

    #[test]
    fn worktree_merge_batch_auto_restack_skips_dirty_child_worktree_and_preserves_fork_point() {
        let dir = tempfile::tempdir().expect("temp repo");
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
        )
        .unwrap();
        crate::test_support::git_in(repo, &["add", "base.txt", ".waylode/ci.toml"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "init"]);

        crate::test_support::git_in(repo, &["checkout", "-q", "-b", "feat/parent"]);
        std::fs::write(repo.join("parent.txt"), "parent\n").unwrap();
        crate::test_support::git_in(repo, &["add", "parent.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "parent commit"]);
        let parent_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        crate::test_support::git_in(repo, &["checkout", "-q", "main"]);

        // Check out feat/child in a linked worktree and dirty it.
        let child_wt = dir.path().join("wt-child");
        crate::test_support::git_in(
            repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feat/child",
                child_wt.to_str().unwrap(),
                "feat/parent",
            ],
        );
        std::fs::write(child_wt.join("child.txt"), "child\n").unwrap();
        crate::test_support::git_in(&child_wt, &["add", "child.txt"]);
        crate::test_support::git_in(&child_wt, &["commit", "-q", "-m", "child commit"]);
        let child_oid_before = crate::engine::git_cli::git_text(&child_wt, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        // Leave an uncommitted dirty edit in child_wt.
        std::fs::write(child_wt.join("child.txt"), "dirty edit\n").unwrap();
        crate::test_support::trust_repo(repo);

        let workbench = crate::workbench::WorkbenchState::default();
        let res = worktree_merge_batch_guarded_with_mode(
            &workbench,
            repo.to_str().unwrap(),
            Some("main"),
            &[WorktreeMergeBatchLane {
                worktree_path: None,
                branch: "feat/parent".to_string(),
                source_oid: Some(parent_oid.clone()),
                squash: Some(true),
                commit_message: None,
                hot_files: None,
                verify_in_scratch: Some(true),
            }],
            true,
            &|| Ok(crate::engine::land_queue::PostLandRestackMode::Auto),
            &|r, argv| guard_argv(r, argv),
        )
        .expect("auto restack with dirty child");

        assert_eq!(res.outcomes.iter().filter(|o| o.ok).count(), 1);
        assert_eq!(res.restack_steps.len(), 1);
        assert_eq!(res.restack_steps[0].branch, "feat/child");
        assert_eq!(res.restack_steps[0].status, RestackStatus::Skipped);
        let note = res.restack_steps[0].note.as_deref().unwrap_or_default();
        assert!(note.contains("uncommitted changes"), "{note}");

        let child_oid_after = crate::engine::git_cli::git_text(&child_wt, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        assert_eq!(
            child_oid_after, child_oid_before,
            "dirty child worktree must never be auto-rebased"
        );
        let meta = crate::engine::GitWriter::read_stack_metadata(repo).expect("stack metadata");
        let child_meta = meta.get("feat/child").expect("child metadata");
        assert_eq!(child_meta.parent_branch, "main");
        assert_eq!(child_meta.base_oid.as_deref(), Some(parent_oid.as_str()));
    }

    #[test]
    fn worktree_merge_batch_auto_restack_isolates_conflict_to_affected_chain() {
        let dir = tempfile::tempdir().expect("temp repo");
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("conflict.txt"), "base\n").unwrap();
        std::fs::create_dir_all(repo.join(".waylode")).unwrap();
        std::fs::write(
            repo.join(".waylode/ci.toml"),
            "[[step]]\nname = \"ok\"\nprogram = \"cargo\"\nargs = [\"--version\"]\n",
        )
        .unwrap();
        crate::test_support::git_in(repo, &["add", "conflict.txt", ".waylode/ci.toml"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "init"]);

        crate::test_support::git_in(repo, &["checkout", "-q", "-b", "feat/parent"]);
        std::fs::write(repo.join("parent.txt"), "parent\n").unwrap();
        crate::test_support::git_in(repo, &["add", "parent.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "parent commit"]);
        let parent_oid = crate::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        // Conflicting child chain: modifies conflict.txt which main also modifies.
        crate::test_support::git_in(
            repo,
            &["checkout", "-q", "-b", "feat/child-bad", "feat/parent"],
        );
        std::fs::write(repo.join("conflict.txt"), "child-bad-version\n").unwrap();
        crate::test_support::git_in(repo, &["add", "conflict.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "child bad"]);

        crate::test_support::git_in(
            repo,
            &[
                "checkout",
                "-q",
                "-b",
                "feat/grandchild-bad",
                "feat/child-bad",
            ],
        );
        std::fs::write(repo.join("grandchild-bad.txt"), "gc\n").unwrap();
        crate::test_support::git_in(repo, &["add", "grandchild-bad.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "grandchild bad"]);

        // Clean sibling chain: touches an unrelated file.
        crate::test_support::git_in(
            repo,
            &["checkout", "-q", "-b", "feat/child-good", "feat/parent"],
        );
        std::fs::write(repo.join("good.txt"), "good\n").unwrap();
        crate::test_support::git_in(repo, &["add", "good.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "child good"]);

        // Advance main on conflict.txt so feat/parent lands cleanly but feat/child-bad conflicts on rebase.
        crate::test_support::git_in(repo, &["checkout", "-q", "main"]);
        std::fs::write(repo.join("conflict.txt"), "main-version\n").unwrap();
        crate::test_support::git_in(repo, &["add", "conflict.txt"]);
        crate::test_support::git_in(repo, &["commit", "-q", "-m", "main conflict edit"]);
        crate::test_support::trust_repo(repo);

        let workbench = crate::workbench::WorkbenchState::default();
        let res = worktree_merge_batch_guarded_with_mode(
            &workbench,
            repo.to_str().unwrap(),
            Some("main"),
            &[WorktreeMergeBatchLane {
                worktree_path: None,
                branch: "feat/parent".to_string(),
                source_oid: Some(parent_oid),
                squash: Some(true),
                commit_message: None,
                hot_files: None,
                verify_in_scratch: Some(true),
            }],
            true,
            &|| Ok(crate::engine::land_queue::PostLandRestackMode::Auto),
            &|r, argv| guard_argv(r, argv),
        )
        .expect("auto restack conflict isolation");

        // Parent landing MUST remain intact.
        assert_eq!(res.outcomes.iter().filter(|o| o.ok).count(), 1);
        assert!(res.outcomes[0].ok);
        let new_main = crate::engine::git_cli::git_text(repo, &["rev-parse", "main"])
            .unwrap()
            .trim()
            .to_string();
        assert!(
            repo.join("parent.txt").exists()
                || crate::engine::git_cli::git_text(repo, &["show", "main:parent.txt"]).is_ok(),
            "landed parent change must remain on main"
        );

        let by_branch: std::collections::HashMap<&str, &PostLandRestackStep> = res
            .restack_steps
            .iter()
            .map(|o| (o.branch.as_str(), o))
            .collect();
        assert_eq!(by_branch["feat/child-bad"].status, RestackStatus::Conflict);
        assert_eq!(
            by_branch["feat/grandchild-bad"].status,
            RestackStatus::Skipped
        );
        assert_eq!(
            by_branch["feat/child-good"].status,
            RestackStatus::Restacked
        );

        let good_parent =
            crate::engine::git_cli::git_text(repo, &["rev-parse", "feat/child-good^"])
                .unwrap()
                .trim()
                .to_string();
        assert_eq!(good_parent, new_main);
    }

    #[cfg(unix)]
    #[test]
    fn move_worktree_guarded_refuses_when_active_process_uses_source_path() {
        let dir = tempfile::tempdir().expect("temp repo");
        let repo = dir.path().join("repo");
        let lane = dir.path().join("lane");
        let moved = dir.path().join("lane-moved");
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main", "."]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Tester"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "base.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "init"]);
        crate::test_support::git_in(
            &repo,
            &[
                "worktree",
                "add",
                "-b",
                "feature/busy",
                lane.to_str().unwrap(),
            ],
        );
        crate::test_support::trust_repo(&repo);
        crate::test_support::trust_repo(&lane);

        use crate::procguard::LockedSpawn as _;
        let workbench = crate::workbench::WorkbenchState::for_profile(&dir.path().join("board"));
        let tabs = crate::terminal::session_ledger::SessionLedger::in_memory();
        let mut child = std::process::Command::new("sh")
            .args(["-c", "read line"])
            .current_dir(&lane)
            .stdin(std::process::Stdio::piped())
            .spawn_locked()
            .expect("spawn process in worktree");

        // The Manvi on this machine may not know the command yet; what is asked
        // of it is held by `the_gate_reads_the_line_git_runs`.
        let gate = |_: &str, _: &GateArgv<'_>| Ok(allowed_for_tests());
        let refused = move_worktree_guarded(
            &workbench,
            &tabs,
            repo.to_str().unwrap(),
            lane.to_str().unwrap(),
            moved.to_str().unwrap(),
            &gate,
        )
        .expect_err("move_worktree_guarded must refuse while a process uses source_path")
        .into_message();
        assert!(
            refused.contains("still using this worktree") && refused.contains("before moving"),
            "expected active-process refusal, got: {refused}"
        );
        assert!(lane.is_dir());
        assert!(!moved.exists());

        drop(child.stdin.take());
        let _ = child.wait();

        move_worktree_guarded(
            &workbench,
            &tabs,
            repo.to_str().unwrap(),
            lane.to_str().unwrap(),
            moved.to_str().unwrap(),
            &gate,
        )
        .expect("move_worktree_guarded succeeds once process exits");
        assert!(!lane.exists());
        assert!(moved.is_dir());
    }

    #[test]
    fn a_repair_asks_the_gate_and_carries_the_tabs() {
        let (main, parent, paths) = crate::test_support::repo_with_worktrees(1);
        crate::test_support::trust_repo(main.path());
        let to = parent.path().join("by-hand");
        std::fs::rename(&paths[0], &to).expect("moved by hand");
        let tabs = crate::terminal::session_ledger::SessionLedger::in_memory();
        let seen = std::sync::Mutex::new(Vec::<Vec<String>>::new());
        let gate = |_: &str, argv: &GateArgv<'_>| {
            seen.lock()
                .unwrap()
                .push(argv.iter().map(|s| (*s).to_string()).collect());
            Ok(allowed_for_tests())
        };
        let moved = MovedByHand {
            recorded: paths[0].to_str().unwrap().to_owned(),
            now_at: to.to_str().unwrap().to_owned(),
        };
        let repo = main.path().to_str().unwrap();
        let done = repair_worktree_guarded(&tabs, repo, Some(&moved), &[], &gate)
            .expect("the repair")
            .output;
        assert_eq!(done.moved.len(), 1);
        repair_worktree_guarded(&tabs, repo, None, &[], &gate).expect("a repair of the links");
        assert_eq!(
            seen.into_inner().unwrap(),
            [
                vec!["git", "worktree", "repair", to.to_str().unwrap()],
                vec!["git", "worktree", "repair"],
            ]
        );
    }

    fn allowed_for_tests() -> crate::harness::PolicyVerdict {
        use crate::harness::{PolicyStatus, PolicyVerdict};
        PolicyVerdict {
            status: PolicyStatus::Allowed,
            checked: true,
            target: String::new(),
            rule: String::new(),
            severity: String::new(),
            reason: String::new(),
            demoted: String::new(),
            grant_id: String::new(),
            granted_by: String::new(),
            widened: String::new(),
            degraded: Vec::new(),
            task_id: String::new(),
            detail: String::new(),
            detail_code: String::new(),
            ticket_id: String::new(),
            key_id: String::new(),
        }
    }
}
