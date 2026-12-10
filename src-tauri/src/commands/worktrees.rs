//! Worktree lifecycle commands: list, add, remove, lock, merge teardown, routes, summaries.

use super::*;
use crate::engine::worktree::MergeTeardownError;
use crate::ipc_error::CommandError;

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
                &|repo, argv| guard(repo, argv),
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
            &|repo, argv| guard(repo, argv),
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
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        policy = Some(gate(repo_path, &refs)?);
    }
    let mut judge = |args: &[&str]| -> Result<(), CommandError> {
        let argv: Vec<&str> = std::iter::once("git").chain(args.iter().copied()).collect();
        let verdict = gate(repo_path, &argv)?;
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
        run_hooks,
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
    let mut judge = |args: &[&str]| -> Result<(), CommandError> {
        let argv: Vec<&str> = std::iter::once("git").chain(args.iter().copied()).collect();
        let verdict = gate(repo_path, &argv)?;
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

/// Detects Conductor (`conductor.json`, `.conductor/settings.toml`,
/// `.conductor/settings.local.toml`) and Cursor (`.cursor/worktrees.json`)
/// worktree hook files and returns conversion previews for `.waylode/hooks.json`.
/// Reads only; never executes competitor files.
#[tauri::command(async)]
pub async fn cmd_detect_competitor_hooks(
    repo_path: String,
) -> Result<Vec<crate::engine::worktree_hooks_import::CompetitorHooksCandidate>, IpcError> {
    off_thread(move || {
        let repo = crate::engine::git_cli::validate_repo(&repo_path)?;
        crate::engine::detect_competitor_hooks(&repo)
    })
    .await
}

/// One-time import of a detected Conductor or Cursor hook file into
/// `.waylode/hooks.json`. Refuses to overwrite an existing `.waylode/hooks.json`
/// unless `overwrite` is explicitly true, and records byte-for-byte approval
/// when `approve` is true.
#[tauri::command(async)]
pub async fn cmd_import_competitor_hooks(
    repo_path: String,
    source_file: String,
    overwrite: bool,
    approve: bool,
) -> Result<crate::engine::worktree_hooks::WorktreeHooksPreview, IpcError> {
    off_thread(move || {
        let repo = crate::engine::git_cli::validate_repo(&repo_path)?;
        crate::engine::import_competitor_hooks(&repo, &source_file, overwrite, approve)
    })
    .await
}

/// Saves edited worktree lifecycle hooks to `.waylode/hooks.json` from the
/// inline WorktreesPanel editor and optionally approves the exact written file.
#[tauri::command(async)]
pub async fn cmd_save_worktree_hooks(
    repo_path: String,
    config: crate::engine::worktree_hooks::WorktreeHooksConfig,
    approve: bool,
) -> Result<crate::engine::worktree_hooks::WorktreeHooksPreview, IpcError> {
    off_thread(move || {
        let repo = crate::engine::git_cli::validate_repo(&repo_path)?;
        crate::engine::save_worktree_hooks(&repo, &config, approve)
    })
    .await
}

/// Reads `.worktreeinclude` from the repository root (regular file, bounded).
#[tauri::command(async)]
pub async fn cmd_read_worktree_include(
    repo_path: String,
) -> Result<crate::engine::cow_clone::worktree_include::WorktreeIncludeFile, IpcError> {
    off_thread(move || {
        let repo = crate::engine::git_cli::validate_repo(&repo_path)?;
        crate::engine::cow_clone::worktree_include::read_worktree_include(&repo)
    })
    .await
}

/// Atomically writes `.worktreeinclude` at the repository root after verifying
/// repository trust and size/regular-file guardrails.
#[tauri::command(async)]
pub async fn cmd_save_worktree_include(
    repo_path: String,
    content: String,
) -> Result<crate::engine::cow_clone::worktree_include::WorktreeIncludeFile, IpcError> {
    off_thread(move || {
        let repo = crate::engine::git_cli::validate_repo(&repo_path)?;
        crate::engine::cow_clone::worktree_include::save_worktree_include(&repo, &content)
    })
    .await
}

/// Result of launching a worktree's approved `run` action in a dedicated PTY session.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct WorktreeRunLaunched {
    pub session_id: String,
    pub port: u16,
    pub worktree_path: String,
    pub commands: Vec<String>,
    pub file: String,
}

/// Validates repository trust, exact-content approval, and the harness command
/// gate for `.gitpulse/hooks` `run` commands, allocates a free local port
/// (`WAYLODE_PORT` / `GITPULSE_PORT`), and spawns an attachable PTY session
/// bound to `worktree_path`.
#[tauri::command(async)]
pub async fn cmd_run_worktree_action(
    app: AppHandle,
    state: State<'_, crate::terminal::TerminalSessions>,
    repo_path: String,
    worktree_path: String,
    rows: Option<u16>,
    cols: Option<u16>,
) -> Result<WorktreeRunLaunched, IpcError> {
    let state = state.inner().clone();
    off_thread(move || {
        let repo = crate::engine::git_cli::validate_repo(&repo_path)?;
        let wt = crate::engine::git_cli::validate_repo(&worktree_path)?;
        let wt_text = wt.to_str().ok_or("Worktree path is not UTF-8")?.to_string();
        let branch = crate::engine::worktree::list_worktrees_scanned(
            &repo_path,
            crate::engine::worktree::ScanDepth::Listing,
        )
        .ok()
        .and_then(|list| {
            list.into_iter()
                .find(|entry| std::path::Path::new(&entry.path) == wt.as_path())
                .and_then(|entry| entry.branch)
        });
        let plan = crate::engine::prepare_worktree_run_action(&repo, &wt, branch.as_deref())?;
        let spawned = crate::terminal::spawn_session_recorded(
            &app,
            &state,
            &wt_text,
            None,
            rows.unwrap_or(24),
            cols.unwrap_or(80),
            Some(plan.program),
            Some(plan.args),
            Some(plan.env),
            crate::terminal::OutputSink::from_fn(|_, _| Ok(())),
            crate::terminal::session_ledger::SpawnHints::default(),
        )?;
        // Detach the discard sink immediately so the adopting frontend tab can
        // attach cleanly via `cmd_terminal_attach`.
        let _ = crate::terminal::detach_session(&state, &spawned.id);
        Ok(WorktreeRunLaunched {
            session_id: spawned.id,
            port: plan.port,
            worktree_path: wt_text,
            commands: plan.commands,
            file: plan.file,
        })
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
        remove_worktree_guarded(
            &workbench,
            &repo_path,
            &target_path,
            force,
            &|repo, argv| guard(repo, argv),
        )
    })
    .await
}

/// The command gate as a worktree teardown is handed it: the repository and
/// the full argv (program first). The command supplies [`guard`]; a test
/// supplies the harness gate without the user-action mark.
pub(crate) type WorktreeGate<'a> =
    &'a dyn Fn(&str, &[&str]) -> Result<crate::harness::PolicyVerdict, String>;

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
    let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
    let policy = gate(repo_path, &refs)?;
    let output = crate::engine::worktree::remove_worktree(repo_path, target_path, force)?;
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
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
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
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        crate::engine::worktree::unlock_worktree(&repo_path, &target_path)?;
        Ok(Guarded { policy, output: () })
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_prune_worktree(repo_path: String) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        let argv_owned = crate::engine::worktree::prune_worktree_argv();
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        crate::engine::worktree::prune_worktree(&repo_path)?;
        Ok(Guarded { policy, output: () })
    })
    .await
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
            &|repo, argv| guard(repo, argv),
        ))
    })
    .await
    .map_err(|e| e.message)?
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
    let mut gate = |args: &[&str]| -> Result<(), CommandError> {
        let argv: Vec<&str> = std::iter::once("git").chain(args.iter().copied()).collect();
        let verdict = judge(repo_path, &argv)?;
        policy.get_or_insert(verdict);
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
            false,
            &mut gate,
        )?
    };
    Ok(Guarded {
        policy: policy.ok_or_else(|| {
            MergeTeardownError::from(
                "The merge ran without being judged by the policy gate.".to_string(),
            )
        })?,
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
    pub worktree_removed: bool,
    pub removal_error: Option<String>,
    pub branch_deleted: bool,
    pub branch_error: Option<String>,
    pub error_code: Option<String>,
    pub error: Option<String>,
    pub conflict_paths: Vec<String>,
    pub held_reason: Option<crate::engine::merge_tree::HeldReason>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorktreeMergeBatchResult {
    pub target_branch: String,
    pub before_oid: Option<String>,
    pub after_oid: Option<String>,
    pub policy: crate::harness::PolicyVerdict,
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
        worktree_removed: false,
        removal_error: None,
        branch_deleted: false,
        branch_error: None,
        error_code: Some(code.to_string()),
        error: Some(message),
        conflict_paths,
        held_reason,
    }
}

/// Submits a batch of lane merges for a single target branch through
/// [`crate::engine::land_queue::global_land_queue`], isolating per-lane failures
/// and optionally tearing down cleanly landed worktrees.
#[tauri::command(async)]
pub async fn cmd_worktree_merge_batch(
    repo_path: String,
    target_branch: Option<String>,
    lanes: Vec<WorktreeMergeBatchLane>,
    remove_worktrees: Option<bool>,
    workbench: State<'_, crate::workbench::WorkbenchState>,
) -> Result<WorktreeMergeBatchResult, IpcError> {
    let workbench = workbench.inner().clone();
    off_thread(move || {
        worktree_merge_batch_guarded(
            &workbench,
            &repo_path,
            target_branch.as_deref(),
            &lanes,
            remove_worktrees,
            &|repo, argv| guard(repo, argv),
        )
    })
    .await
}

pub(crate) fn worktree_merge_batch_guarded(
    workbench: &crate::workbench::WorkbenchState,
    repo_path: &str,
    target_branch: Option<&str>,
    lanes: &[WorktreeMergeBatchLane],
    remove_worktrees: Option<bool>,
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
        fold.record(judge(repo_path, &["git", "merge", merge_flag, branch])?);

        let mut req =
            crate::engine::land_queue::LandRequest::new(&repo, branch, &target, &resolved_oid);
        req.squash = squash;
        req.commit_message = lane.commit_message.clone();
        req.hot_files = lane.hot_files.clone().unwrap_or_default();
        req.verify_in_scratch = lane.verify_in_scratch.unwrap_or(false);
        queued_indices.push(idx);
        requests.push(req);
    }

    if !requests.is_empty() {
        let queue_outcomes =
            crate::engine::land_queue::global_land_queue().submit_batch_static(requests);
        for (idx, res) in queued_indices.into_iter().zip(queue_outcomes) {
            let lane = &lanes[idx];
            outcomes[idx] = Some(match res {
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
                    let mut worktree_removed = false;
                    let mut removal_error = None;
                    let mut branch_deleted = false;
                    let mut branch_error = None;

                    let explicit_wt_path = lane
                        .worktree_path
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    let resolved_wt_path = explicit_wt_path.clone().or_else(|| {
                        crate::engine::worktree::linked_worktree_path_for_branch(
                            repo_path,
                            &landed.branch,
                        )
                    });
                    let should_remove = remove_worktrees.unwrap_or_else(|| {
                        resolved_wt_path
                            .as_deref()
                            .is_some_and(crate::engine::worktree::is_gitpulse_lane_path)
                    });

                    if should_remove {
                        let mut safe_to_delete_branch = true;
                        match crate::engine::worktree::check_branch_locked_in(&repo, &landed.branch)
                        {
                            Ok(Some(reason)) => {
                                removal_error = Some(reason.clone());
                                branch_error = Some(reason);
                                safe_to_delete_branch = false;
                            }
                            Err(err) => {
                                let msg = format!(
                                    "Could not read locked branches, so worktree and branch were kept: {}",
                                    err.message()
                                );
                                removal_error = Some(msg.clone());
                                branch_error = Some(msg);
                                safe_to_delete_branch = false;
                            }
                            Ok(None) => {}
                        }

                        if safe_to_delete_branch {
                            if let Some(wt_path) = resolved_wt_path.as_deref() {
                                if let Err(err) = workbench.refuse_if_in_use(wt_path) {
                                    removal_error = Some(err);
                                    safe_to_delete_branch = false;
                                } else {
                                    let clean = crate::engine::worktree::user_changed_paths(wt_path)
                                        .map(|(dirty, truncated)| dirty.is_empty() && !truncated)
                                        .unwrap_or(false);
                                    if !clean {
                                        removal_error = Some(
                                            "The worktree has uncommitted changes or could not be checked, so it was kept."
                                                .to_string(),
                                        );
                                        safe_to_delete_branch = false;
                                    } else {
                                        let remove_argv =
                                            crate::engine::worktree::remove_worktree_argv(
                                                wt_path, false,
                                            );
                                        let remove_refs: Vec<&str> =
                                            remove_argv.iter().map(String::as_str).collect();
                                        match judge(repo_path, &remove_refs) {
                                            Ok(v) => {
                                                fold.record(v);
                                                match crate::engine::worktree::remove_worktree(
                                                    repo_path, wt_path, false,
                                                ) {
                                                    Ok(_) => worktree_removed = true,
                                                    Err(err) => {
                                                        removal_error =
                                                            Some(err.message().to_string());
                                                        safe_to_delete_branch = false;
                                                    }
                                                }
                                            }
                                            Err(err) => {
                                                removal_error = Some(err);
                                                safe_to_delete_branch = false;
                                            }
                                        }
                                    }
                                }
                            }
                        }

                        if safe_to_delete_branch {
                            let force_del = lane.squash.unwrap_or(false);
                            match GitWriter::delete_branch_argv(&landed.branch, force_del) {
                                Ok(del_argv) => {
                                    let del_refs: Vec<&str> =
                                        del_argv.iter().map(String::as_str).collect();
                                    match judge(repo_path, &del_refs) {
                                        Ok(v) => {
                                            fold.record(v);
                                            match GitWriter::delete_branch(
                                                repo_path,
                                                &landed.branch,
                                                force_del,
                                            ) {
                                                Ok(_) => branch_deleted = true,
                                                Err(err) => {
                                                    branch_error = Some(err.message().to_string());
                                                }
                                            }
                                        }
                                        Err(err) => branch_error = Some(err),
                                    }
                                }
                                Err(err) => branch_error = Some(err.message().to_string()),
                            }
                        }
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
                        worktree_removed,
                        removal_error,
                        branch_deleted,
                        branch_error,
                        error_code: None,
                        error: None,
                        conflict_paths: Vec::new(),
                        held_reason: None,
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
            });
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
            &crate::engine::cow_clone::CacheSelection::default(),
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
}

#[derive(Debug, Serialize)]
pub struct InboxMessageReceipt {
    pub ok: bool,
    pub thread_key: Option<String>,
    pub message: crate::engine::agent_bus::AgentBusMessage,
}

#[derive(Debug, Clone, Serialize)]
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
        let mut threads = crate::engine::agent_bus::list_inbox_threads(
            &repo_path,
            agent_id.as_deref(),
            status.as_deref(),
        )?;
        if let Some(tk) = thread_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            threads.retain(|t| t.thread_key == tk);
        }
        let total = threads.len();
        let cap = limit.unwrap_or(100).clamp(1, 256);
        if threads.len() > cap {
            threads.truncate(cap);
        }
        let lanes = crate::engine::agent_bus::list_lanes(&repo_path)?;
        let (peers, peers_hidden) = listed_peers(&repo_path, false)?;
        let handoffs = crate::engine::agent_bus::list_work_handoffs(&repo_path, None, None)?;
        Ok(InboxSnapshot {
            ok: true,
            repo_path,
            threads,
            lanes,
            peers,
            peers_hidden,
            handoffs,
            total,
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
        let message = crate::engine::agent_bus::post_thread_message(
            &repo_path,
            crate::engine::agent_bus::MessageOrigin::Person,
            &from_agent,
            to_agent.as_deref(),
            Some(&thread_key),
            effective_kind,
            &effective_body,
            branch.as_deref(),
        )?;
        Ok(InboxMessageReceipt {
            ok: true,
            thread_key: Some(thread_key),
            message,
        })
    })
    .await
}

/// Posts a reply or direct/broadcast coordination message onto `messages.json`.
#[tauri::command(async)]
pub async fn cmd_worktree_send_message(
    repo_path: String,
    from_agent: String,
    to_agent: Option<String>,
    thread_key: Option<String>,
    kind: Option<String>,
    body: String,
    branch: Option<String>,
) -> Result<InboxMessageReceipt, IpcError> {
    off_thread(move || {
        crate::repository_trust::require(std::path::Path::new(&repo_path))?;
        crate::engine::process::mark_user_action(&repo_path);
        let effective_kind = kind.as_deref().unwrap_or("note");
        let message = crate::engine::agent_bus::post_thread_message(
            &repo_path,
            crate::engine::agent_bus::MessageOrigin::Person,
            &from_agent,
            to_agent.as_deref(),
            thread_key.as_deref(),
            effective_kind,
            &body,
            branch.as_deref(),
        )?;
        Ok(InboxMessageReceipt {
            ok: true,
            thread_key: message.thread_key.clone(),
            message,
        })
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
        let message = crate::engine::agent_bus::withdraw_ask(
            &repo_path,
            crate::engine::agent_bus::MessageOrigin::Person,
            &from_agent,
            &thread_key,
            &reason,
        )?;
        Ok(InboxMessageReceipt {
            ok: true,
            thread_key: Some(thread_key),
            message,
        })
    })
    .await
}

/// Posts a developer answer onto an open structured ask thread (`thread_key`).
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
        let message = crate::engine::agent_bus::answer_ask(
            &repo_path,
            crate::engine::agent_bus::MessageOrigin::Person,
            &from_agent,
            &thread_key,
            &body,
        )?;
        Ok(InboxMessageReceipt {
            ok: true,
            thread_key: Some(thread_key),
            message,
        })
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
    flights: State<'_, crate::singleflight::IpcSingleFlight>,
    repo_path: String,
    include_hidden: Option<bool>,
) -> Result<AgentPeersSnapshot, IpcError> {
    let include_hidden = include_hidden.unwrap_or(false);
    flights
        .agent_peers
        .run((repo_path.clone(), include_hidden), move || async move {
            off_thread(move || {
                let (peers, peers_hidden) = listed_peers(&repo_path, include_hidden)?;
                let handoffs =
                    crate::engine::agent_bus::list_work_handoffs(&repo_path, None, None)?;
                Ok(AgentPeersSnapshot {
                    ok: true,
                    repo_path,
                    peers,
                    peers_hidden,
                    handoffs,
                })
            })
            .await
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
                    branch,
                    worktree_path,
                    base_commit,
                    handoff_id,
                    transfer_claims: transfer_claims.unwrap_or(false),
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
        let gate = |repo: &str, argv: &[&str]| {
            judged
                .borrow_mut()
                .push(argv.iter().map(|s| (*s).to_string()).collect());
            crate::harness::guard_command(repo, argv)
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
            vec![
                "git",
                "worktree",
                "add",
                "-b",
                "feat/zc",
                zc_target.to_str().expect("zc"),
            ]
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
            vec![
                "git",
                "worktree",
                "add",
                "--no-checkout",
                "-b",
                "feat/sparse",
                sparse_target.to_str().expect("sparse"),
            ]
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
            &|repo, argv| crate::harness::guard_command(repo, argv),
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
            &|r, argv| crate::harness::guard_command(r, argv),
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
            &|r, argv| crate::harness::guard_command(r, argv),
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

    #[test]
    fn worktree_merge_batch_guarded_lands_clean_lanes_and_isolates_conflicts() {
        let dir = tempfile::tempdir().expect("temp repo");
        let repo = dir.path();
        crate::test_support::git_in(repo, &["init", "-b", "main", "."]);
        crate::test_support::git_in(repo, &["config", "user.name", "Tester"]);
        crate::test_support::git_in(repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("shared.txt"), "base\n").unwrap();
        crate::test_support::git_in(repo, &["add", "shared.txt"]);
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
            Some(false),
            &|r, argv| crate::harness::guard_command(r, argv),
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

    #[test]
    fn worktree_merge_batch_guarded_refuses_reverted_lane_and_keeps_branch() {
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
            Some(false),
            &|r, argv| crate::harness::guard_command(r, argv),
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
            Some(true),
            &|r, argv| crate::harness::guard_command(r, argv),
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
    fn worktree_merge_batch_guarded_default_teardown_and_overrides() {
        let dir = tempfile::tempdir().expect("temp repo");
        let root = crate::engine::process::canonicalize_plain(dir.path()).unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main", "."]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Tester"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "base.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "init"]);
        crate::engine::worktree::ensure_gitpulse_lane_excluded(&repo).unwrap();
        crate::test_support::trust_repo(&repo);

        let lane_dir = repo.join(".gitpulse/worktrees");
        std::fs::create_dir_all(&lane_dir).unwrap();

        let make_wt = |wt: &std::path::Path, branch: &str, file: &str| {
            crate::test_support::git_in(
                &repo,
                &["worktree", "add", "-q", "-b", branch, wt.to_str().unwrap()],
            );
            crate::test_support::trust_repo(wt);
            std::fs::write(wt.join(file), format!("{branch}\n")).unwrap();
            crate::test_support::git_in(wt, &["add", file]);
            crate::test_support::git_in(wt, &["commit", "-q", "-m", branch]);
        };

        // 1. Clean .gitpulse/worktrees/ agent lane -> removed by default (None)
        let wt_clean = lane_dir.join("agent-clean");
        make_wt(&wt_clean, "lane/agent-clean", "clean.txt");

        // 2. Dirty .gitpulse/worktrees/ agent lane -> kept with removal_error
        let wt_dirty = lane_dir.join("agent-dirty");
        make_wt(&wt_dirty, "lane/agent-dirty", "dirty.txt");
        std::fs::write(wt_dirty.join("uncommitted.txt"), "wip\n").unwrap();

        // 3. Locked .gitpulse/worktrees/ agent lane -> kept with removal_error
        let wt_locked = lane_dir.join("agent-locked");
        make_wt(&wt_locked, "lane/agent-locked", "locked.txt");
        crate::test_support::git_in(
            &repo,
            &[
                "worktree",
                "lock",
                "--reason",
                "keep",
                wt_locked.to_str().unwrap(),
            ],
        );

        // 4. Non-agent sibling worktree -> kept by default (None)
        let wt_sibling = root.join("repo.sibling");
        make_wt(&wt_sibling, "feat/sibling", "sibling.txt");

        // 5. Clean .gitpulse/worktrees/ agent lane with explicit Some(false) -> kept
        let wt_explicit_keep = lane_dir.join("agent-keep");
        make_wt(&wt_explicit_keep, "lane/agent-keep", "keep.txt");

        let workbench = crate::workbench::WorkbenchState::default();
        let lane = |wt: &std::path::Path, branch: &str| WorktreeMergeBatchLane {
            worktree_path: Some(wt.to_string_lossy().into_owned()),
            branch: branch.to_string(),
            source_oid: None,
            squash: Some(true),
            commit_message: None,
            hot_files: None,
            verify_in_scratch: None,
        };

        let res = worktree_merge_batch_guarded(
            &workbench,
            repo.to_str().unwrap(),
            Some("main"),
            &[
                lane(&wt_clean, "lane/agent-clean"),
                lane(&wt_dirty, "lane/agent-dirty"),
                lane(&wt_locked, "lane/agent-locked"),
                lane(&wt_sibling, "feat/sibling"),
            ],
            None,
            &|r, argv| crate::harness::guard_command(r, argv),
        )
        .expect("batch merge with omitted remove_worktrees");

        assert_eq!(res.outcomes.len(), 4);
        // Clean agent lane: removed and branch deleted
        assert!(res.outcomes[0].ok, "{:?}", res.outcomes[0]);
        assert!(res.outcomes[0].worktree_removed, "{:?}", res.outcomes[0]);
        assert!(res.outcomes[0].branch_deleted, "{:?}", res.outcomes[0]);
        assert!(!wt_clean.exists(), "clean agent lane must be removed");

        // Dirty agent lane: landed, worktree & branch preserved
        assert!(res.outcomes[1].ok, "{:?}", res.outcomes[1]);
        assert!(!res.outcomes[1].worktree_removed, "{:?}", res.outcomes[1]);
        assert!(!res.outcomes[1].branch_deleted, "{:?}", res.outcomes[1]);
        assert!(
            res.outcomes[1].removal_error.is_some(),
            "{:?}",
            res.outcomes[1]
        );
        assert!(wt_dirty.exists(), "dirty agent lane must be preserved");

        // Locked agent lane: landed, worktree & branch preserved
        assert!(res.outcomes[2].ok, "{:?}", res.outcomes[2]);
        assert!(!res.outcomes[2].worktree_removed, "{:?}", res.outcomes[2]);
        assert!(!res.outcomes[2].branch_deleted, "{:?}", res.outcomes[2]);
        assert!(
            res.outcomes[2].removal_error.is_some(),
            "{:?}",
            res.outcomes[2]
        );
        assert!(wt_locked.exists(), "locked agent lane must be preserved");

        // Non-agent sibling worktree: landed, kept by default
        assert!(res.outcomes[3].ok, "{:?}", res.outcomes[3]);
        assert!(!res.outcomes[3].worktree_removed, "{:?}", res.outcomes[3]);
        assert!(!res.outcomes[3].branch_deleted, "{:?}", res.outcomes[3]);
        assert!(
            wt_sibling.exists(),
            "non-agent worktree must be kept by default"
        );

        // Explicit remove_worktrees: Some(false) retains clean agent lane
        let kept = worktree_merge_batch_guarded(
            &workbench,
            repo.to_str().unwrap(),
            Some("main"),
            &[lane(&wt_explicit_keep, "lane/agent-keep")],
            Some(false),
            &|r, argv| crate::harness::guard_command(r, argv),
        )
        .expect("batch merge with explicit remove_worktrees = false");
        assert!(kept.outcomes[0].ok, "{:?}", kept.outcomes[0]);
        assert!(!kept.outcomes[0].worktree_removed, "{:?}", kept.outcomes[0]);
        assert!(!kept.outcomes[0].branch_deleted, "{:?}", kept.outcomes[0]);
        assert!(
            wt_explicit_keep.exists(),
            "explicit remove_worktrees = false must retain agent lane"
        );
    }
}
