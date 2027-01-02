// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Remote commands: clone, identity, fetch, pull, push, remotes, submodules, repository operations.

use super::*;
use crate::ipc_error::CommandError;
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

/// Tracks repository paths currently running a background trailer hydration
/// pass so rapid open/fetch events do not queue duplicate scans for the same repo.
fn active_hydration_repos() -> &'static Mutex<HashSet<String>> {
    static ACTIVE: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    ACTIVE.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Schedules a bounded background pass of [`GitWriter::hydrate_trailer_session_notes`]
/// so cloned, opened, or fetched repositories materialize `Waylode-Session` trailers
/// into local `refs/notes/gitpulse/sessions` notes without blocking user actions.
///
/// Deduplicates concurrent requests for the same repository path, runs under
/// `Admission::Background` so user-initiated commands keep priority, and relies on
/// `hydrate_trailer_session_notes` to enforce repository trust and `repo_mutation_lock`.
pub(crate) fn spawn_background_trailer_hydration(repo_path: String) {
    let trimmed = repo_path.trim();
    if trimmed.is_empty() {
        return;
    }
    let key = trimmed.to_string();
    {
        let mut active = active_hydration_repos()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !active.insert(key.clone()) {
            return;
        }
    }

    // One for each repository, so several may run at once.
    let spawn_result = crate::supervisor::spawn_one_of_many(
        "waylode-trailer-hydrate",
        "trailer hydration",
        move || {
            struct ActiveGuard(String);
            impl Drop for ActiveGuard {
                fn drop(&mut self) {
                    let mut active = active_hydration_repos()
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    active.remove(&self.0);
                }
            }
            let _guard = ActiveGuard(key.clone());

            let outcome = crate::engine::process::with_background_processes(|| {
                GitWriter::hydrate_trailer_session_notes(
                    &key,
                    Some(crate::engine::provenance::DEFAULT_TRAILER_HYDRATION_LIMIT),
                )
            });
            match outcome {
                Ok(report) if report.hydrated > 0 => {
                    log::debug!(
                        "hydrated {} trailer session note(s) for {} (scanned {}, skipped {})",
                        report.hydrated,
                        key,
                        report.scanned,
                        report.skipped_existing
                    );
                }
                Ok(_) => {}
                Err(err) => {
                    log::debug!(
                        "background trailer hydration skipped for {key}: {}",
                        err.message()
                    );
                }
            }
        },
    );

    if let Err(err) = spawn_result {
        let mut active = active_hydration_repos()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        active.remove(trimmed);
        log::debug!("could not spawn background trailer hydration thread: {err}");
    }
}

/// One step of a clone, sent as the `clone-progress` event while
/// [`cmd_clone_repo`] runs. `id` is the caller's, so a window can tell its
/// clone's progress from another's.
#[derive(Clone, Serialize)]
pub(super) struct CloneProgressEvent {
    id: String,
    #[serde(flatten)]
    progress: CloneProgress,
}

#[tauri::command(async)]
pub async fn cmd_clone_repo(
    app: AppHandle,
    url: String,
    target_dir: String,
    options: Option<CloneOptions>,
    progress_id: Option<String>,
) -> Result<String, IpcError> {
    off_thread(move || {
        use tauri::Emitter;
        let options = options.unwrap_or_default();
        let mut on_progress = |progress: &CloneProgress| {
            if let Some(id) = &progress_id {
                let event = CloneProgressEvent {
                    id: id.clone(),
                    progress: progress.clone(),
                };
                if let Err(error) = app.emit("clone-progress", event) {
                    log::debug!("clone progress event not delivered: {error}");
                }
            }
        };
        let cloned_path = GitWriter::clone_repo_cancellable(
            &url,
            &target_dir,
            &options,
            progress_id.as_deref(),
            &mut on_progress,
        )?;
        spawn_background_trailer_hydration(cloned_path.clone());
        Ok(cloned_path)
    })
    .await
}

/// Stops the clone started with `progress_id` and removes what it had fetched.
/// Returns whether that clone was running; one that is about to start is
/// stopped too, though this answers `false`.
#[tauri::command(async)]
pub async fn cmd_cancel_clone(progress_id: String) -> Result<bool, IpcError> {
    off_thread(move || Ok(GitWriter::cancel_clone(&progress_id))).await
}

/// The folder the Clone dialog starts with. `last_used` is where the last clone
/// went, used while it still exists.
#[tauri::command(async)]
pub async fn cmd_default_clone_dir(last_used: Option<String>) -> Result<Option<String>, IpcError> {
    off_thread(move || Ok(GitWriter::default_clone_dir(last_used.as_deref()))).await
}

/// Where a clone would land and what would stop it. Reads the filesystem only.
#[tauri::command(async)]
pub async fn cmd_preview_clone_destination(
    url: String,
    target_dir: String,
) -> Result<CloneDestinationPreview, IpcError> {
    off_thread(move || GitWriter::preview_clone_destination(&url, &target_dir)).await
}

/// Whether a usable git is installed: missing, older than 2.36, or broken,
/// each with a message the user can act on. Asked once at startup.
#[tauri::command(async)]
pub async fn cmd_git_preflight() -> Result<crate::engine::git_cli::GitPreflight, IpcError> {
    off_thread(|| Ok(crate::engine::git_cli::git_preflight())).await
}

/// Stops the hook-running git command (commit, merge, rebase, …) in flight
/// in this repository, its hook included. Returns how many were stopped;
/// zero when nothing was running, which the UI says rather than pretends.
/// With `remote`, stops the fetches, pulls and pushes instead, and leaves a
/// commit or merge that is running its hooks alone.
#[tauri::command(async)]
pub async fn cmd_cancel_git_hooks(
    repo_path: String,
    remote: Option<bool>,
) -> Result<usize, IpcError> {
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        Ok(if remote.unwrap_or(false) {
            crate::engine::git_cli::cancel_remote_git(&repo)
        } else {
            crate::engine::git_cli::cancel_hooked_git(&repo)
        })
    })
    .await
}

/// The name and email a commit here would be recorded under.
#[tauri::command(async)]
pub async fn cmd_git_identity(repo_path: String) -> Result<GitIdentity, IpcError> {
    off_thread(move || GitWriter::identity(&repo_path)).await
}

/// Sets `user.name` and `user.email` for this repository or globally, after
/// the gate has judged both `git config` lines.
#[tauri::command(async)]
pub async fn cmd_set_git_identity(
    repo_path: String,
    name: String,
    email: String,
    scope: IdentityScope,
) -> Result<Guarded<GitIdentity>, IpcError> {
    off_thread(move || {
        GitWriter::validate_identity(&name, &email)?;
        let fold = VerdictFold::default();
        for argv in GitWriter::identity_argv(scope, name.trim(), email.trim()) {
            fold.record(guard_argv(&repo_path, &argv.line())?);
        }
        let output = GitWriter::set_identity(&repo_path, &name, &email, scope)?;
        Ok(Guarded {
            policy: fold.finish().unwrap_or_else(no_git_verdict),
            output,
        })
    })
    .await
}

/// The local tags a fetch from `remote` with "Prune tags" would delete, for the
/// person to confirm. Read-only and ungated; it asks the remote, so it is
/// admitted as the click it follows. The fetch itself is the guarded
/// [`cmd_fetch`], which refuses any other set of tags.
#[tauri::command(async)]
pub async fn cmd_fetch_prune_tags_preview(
    repo_path: String,
    remote: String,
) -> Result<crate::engine::remotes::PruneTagsPreview, IpcError> {
    off_thread(move || {
        crate::engine::process::mark_user_action(&repo_path);
        crate::engine::remotes::prune_tags_preview(&repo_path, &remote)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_fetch(
    repo_path: String,
    remote: Option<String>,
    options: Option<FetchOptions>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let options = options.unwrap_or_default();
        options.validate_for(remote.as_deref())?;
        let argv = GitWriter::fetch_argv(remote.as_deref(), &options);
        let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
        let policy = guard(&repo_path, &refs)?;
        let output = GitWriter::fetch_with(&repo_path, remote.as_deref(), &options)?;
        spawn_background_trailer_hydration(repo_path);
        Ok(Guarded { policy, output })
    })
    .await
}

/// Fetches on the opt-in auto-fetch timer. Judged by the gate like any
/// fetch, but not as a user action: it runs as background work the spawn
/// gate sheds under load, and it skips a repository another command holds.
#[tauri::command(async)]
pub async fn cmd_auto_fetch(repo_path: String) -> Result<Guarded<AutoFetchOutcome>, IpcError> {
    off_thread(move || {
        let policy = guard_background(&repo_path, &crate::engine::git_writer::AUTO_FETCH_ARGV)?;
        let output = GitWriter::auto_fetch(&repo_path)?;
        if matches!(output, AutoFetchOutcome::Fetched) {
            spawn_background_trailer_hydration(repo_path);
        }
        Ok(Guarded { policy, output })
    })
    .await
}

/// `pull.rebase` as configured for this repository, or `None` when unset.
#[tauri::command(async)]
pub async fn cmd_pull_rebase_config(repo_path: String) -> Result<Option<String>, IpcError> {
    off_thread(move || GitWriter::pull_rebase_config(&repo_path)).await
}

/// Effective Git configuration entries for this repository with their scopes.
#[tauri::command(async)]
pub async fn cmd_list_repo_config(repo_path: String) -> Result<Vec<ConfigEntry>, IpcError> {
    off_thread(move || GitWriter::list_repo_config(&repo_path)).await
}

/// Sets a validated local Git configuration key after the policy gate judges
/// the exact `git config --local` argv.
#[tauri::command(async)]
pub async fn cmd_set_repo_config(
    repo_path: String,
    key: String,
    value: String,
) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        let key = GitWriter::validate_repo_config_key(&key)?;
        let value = GitWriter::validate_repo_config_value(&key, &value)?;
        let argv = GitWriter::set_repo_config_argv(&key, &value);
        let policy = guard_argv(&repo_path, &argv.line())?;
        GitWriter::set_repo_config_value(&repo_path, &key, &value)?;
        Ok(Guarded { policy, output: () })
    })
    .await
}

/// Unsets a validated local Git configuration key so the repository falls back
/// to any inherited global/system/default setting.
#[tauri::command(async)]
pub async fn cmd_unset_repo_config(
    repo_path: String,
    key: String,
) -> Result<Guarded<()>, IpcError> {
    off_thread(move || {
        let key = GitWriter::validate_repo_config_key(&key)?;
        let argv = GitWriter::unset_repo_config_argv(&key);
        let policy = guard_argv(&repo_path, &argv.line())?;
        GitWriter::unset_repo_config_value(&repo_path, &key)?;
        Ok(Guarded { policy, output: () })
    })
    .await
}

/// Reads `$GIT_COMMON_DIR/info/exclude`, returning empty text when absent.
#[tauri::command(async)]
pub async fn cmd_read_git_exclude(repo_path: String) -> Result<String, IpcError> {
    off_thread(move || GitWriter::read_git_exclude(&repo_path)).await
}

/// Atomically writes `$GIT_COMMON_DIR/info/exclude` for this repository and its
/// linked worktrees.
#[tauri::command(async)]
pub async fn cmd_write_git_exclude(repo_path: String, content: String) -> Result<(), IpcError> {
    off_thread(move || {
        crate::engine::process::mark_user_action(&repo_path);
        GitWriter::write_git_exclude(&repo_path, &content)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_pull(
    repo_path: String,
    remote: Option<String>,
    branch: Option<String>,
    rebase: Option<bool>,
    ff_only: Option<bool>,
    autostash: Option<bool>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        // A pull merges or rebases into the working tree, which is what the
        // write gate exists to protect. Judged argv is the executed argv:
        // GitWriter::plan_pull is the single planner.
        let options = PullOptions {
            rebase,
            ff_only: ff_only.unwrap_or(false),
            autostash: autostash.unwrap_or(false),
        };
        let args = GitWriter::plan_pull(&repo_path, remote.as_deref(), branch.as_deref(), options)?;
        let argv: Vec<&str> = std::iter::once("git")
            .chain(args.iter().map(String::as_str))
            .collect();
        let policy = guard(&repo_path, &argv)?;
        let output = GitWriter::pull_planned(&repo_path, &args)?;
        spawn_background_trailer_hydration(repo_path);
        Ok(Guarded { policy, output })
    })
    .await
}

/// Pushes, after the command gate has judged it. A force push is refused by
/// the harness's hard rules, which is the whole reason this call is gated.
///
/// Judged argv is the executed argv: [`GitWriter::plan_push`] is the single
/// planner, and [`GitWriter::push_planned`] runs that same vec. An unpublished
/// branch therefore cannot be judged as a bare `git push` and then fail
/// with git's "no upstream" fatal — the gate sees `-u <remote> <branch>`
/// when that is what will run. A force push judges as `--force-with-lease
/// --force-if-includes`; `--force-with-lease` is still the force flag the
/// harness's `command.force_push` hard rule catches.
///
/// The commits the push would send are scanned for credentials first
/// ([`crate::leak_scan::range`]); `shown_findings` is what the person
/// read before "Push anyway", after that scan refused (see `secret_policy`).
///
/// `confirmed` is the destination a person agreed to, from
/// [`cmd_push_destination`]: `branch` goes there, or nowhere when that is no
/// longer where it would go.
#[tauri::command(async)]
pub async fn cmd_push(
    repo_path: String,
    remote: Option<String>,
    branch: Option<String>,
    force: Option<bool>,
    shown_findings: Option<crate::engine::git_writer::ShownFindings>,
    confirmed: Option<crate::engine::remotes::PushDestination>,
    options: Option<PushOptions>,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let force = force.unwrap_or(false);
        let options = options.unwrap_or_default();
        // A user action from here on, so the version probe a force push makes
        // while planning is admitted rather than shed under load; the command
        // guard would only mark it after the plan.
        crate::engine::process::mark_user_action(&repo_path);
        let args = match (&confirmed, branch.as_deref()) {
            (None, branch) => GitWriter::plan_push_with_options(
                &repo_path,
                remote.as_deref(),
                branch,
                force,
                options,
            )?,
            (Some(to), Some(branch))
                if !force
                    && options == PushOptions::default()
                    && remote.as_deref() == Some(to.remote.as_str()) =>
            {
                GitWriter::plan_confirmed_push(&repo_path, branch, to)?
            }
            _ => {
                return Err(CommandError::from(
                    "A confirmed push names its remote and branch, takes no options, and does \
                     not force",
                ))
            }
        };
        let argv: Vec<&str> = std::iter::once("git")
            .chain(args.iter().map(String::as_str))
            .collect();
        let forced =
            crate::engine::git_writer::force_push_command(std::path::Path::new(&repo_path), &args);
        let policy = match &forced {
            Some(forced) => guard_argv(&repo_path, &forced.line())?,
            None => guard(&repo_path, &argv)?,
        };
        let output = GitWriter::push_planned_with_policy(
            &repo_path,
            &args,
            super::staging::secret_policy(shown_findings),
        )?;
        Ok(Guarded { policy, output })
    })
    .await
}

/// Where a push of `branch` goes when no remote is named, for the confirmation
/// that comes before it. Read-only; [`cmd_push`] takes the answer back.
///
/// With `unconfirmed` it is where that push goes without a confirmation, and an
/// error when `cmd_push` would refuse it: a stack asks this of every branch
/// before it pushes the first. With `remote` it is the push to that remote, as a
/// force push names it, and refused the same way.
#[tauri::command(async)]
pub async fn cmd_push_destination(
    repo_path: String,
    branch: String,
    unconfirmed: Option<bool>,
    remote: Option<String>,
) -> Result<crate::engine::remotes::PushDestination, IpcError> {
    off_thread(move || {
        if let Some(remote) = remote {
            GitWriter::named_push_destination(&repo_path, &remote, &branch)
        } else if unconfirmed.unwrap_or(false) {
            GitWriter::unconfirmed_push_destination(&repo_path, &branch)
        } else {
            GitWriter::push_destination(&repo_path, &branch)
        }
    })
    .await
}

// --- remotes -----------------------------------------------------------

/// Lists configured remotes with their fetch/push URLs. Read-only and ungated.
#[tauri::command(async)]
pub async fn cmd_list_remotes(repo_path: String) -> Result<RemoteList, IpcError> {
    off_thread(move || crate::engine::remotes::list(&repo_path)).await
}

/// Adds, removes, renames, repoints, or prunes a remote.
///
/// The gate runs inside the engine, under the repository lock and against the
/// argv that executes — the same discipline every other mutating path follows.
#[tauri::command(async)]
pub async fn cmd_remote_change(
    repo_path: String,
    change: RemoteChange,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        let (policy, output) = crate::engine::remotes::apply_with(&repo_path, &change, |argv| {
            guard_argv(&repo_path, argv).map_err(CommandError::from)
        })?;
        Ok(Guarded { policy, output })
    })
    .await
}

// --- submodules --------------------------------------------------------

/// Lists embedded submodules and whether each is usable. Read-only and ungated.
#[tauri::command(async)]
pub async fn cmd_list_submodules(repo_path: String) -> Result<SubmoduleList, IpcError> {
    off_thread(move || crate::engine::submodules::list(&repo_path)).await
}

/// Adds, initializes, updates from the remote, syncs, deinitializes, or updates
/// the tracked branch or URL of submodules.
#[tauri::command(async)]
pub async fn cmd_submodule_change(
    repo_path: String,
    change: SubmoduleChange,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        // A URL change that also syncs runs two commands.
        let fold = VerdictFold::default();
        let (policy, output) =
            crate::engine::submodules::apply_with(&repo_path, &change, |argv| {
                let verdict = guard_argv(&repo_path, argv)?;
                fold.record(verdict.clone());
                Ok(verdict)
            })?;
        let policy = fold.finish().unwrap_or(policy);
        Ok(Guarded { policy, output })
    })
    .await
}

/// Reports the multi-step git operation this worktree is parked in, if any.
///
/// Read-only and ungated: it runs on every status refresh, and putting a
/// sidecar round trip in front of a background read would buy no decision.
#[tauri::command(async)]
pub async fn cmd_repo_operation(repo_path: String) -> Result<Option<RepoOperation>, IpcError> {
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        crate::engine::repo_op::detect(&repo)
    })
    .await
}

/// mtime of `FETCH_HEAD` in the shared git dir (worktrees share one), as epoch ms.
pub(crate) fn last_fetch_at_ms(repo: &std::path::Path) -> Result<Option<i64>, CommandError> {
    use crate::engine::git_cli::resolve_git_common_dir;
    use std::time::UNIX_EPOCH;

    let common = resolve_git_common_dir(repo)?;
    let fetch_head = common.join("FETCH_HEAD");
    match std::fs::metadata(&fetch_head) {
        Ok(meta) => {
            let modified = meta
                .modified()
                .map_err(|error| format!("Could not read FETCH_HEAD mtime: {error}"))?;
            let millis = modified
                .duration_since(UNIX_EPOCH)
                .map_err(|error| format!("FETCH_HEAD mtime is before the epoch: {error}"))?
                .as_millis();
            Ok(Some(millis as i64))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("Could not read FETCH_HEAD: {error}").into()),
    }
}

/// The user switched to this repository's tab: credit the hydrate that follows
/// like the user action it is, so it is not deferred behind background
/// refreshes. Trust-checked like any read; runs no Git.
#[tauri::command(async)]
pub async fn cmd_note_tab_activated(repo_path: String) -> Result<(), IpcError> {
    off_thread(move || crate::engine::git_cli::note_tab_activated(&repo_path)).await
}

#[tauri::command(async)]
pub async fn cmd_last_fetch_at(repo_path: String) -> Result<Option<i64>, IpcError> {
    off_thread(move || {
        let repo = validate_repo(&repo_path)?;
        last_fetch_at_ms(&repo)
    })
    .await
}

/// Aborts, continues, or skips the parked operation.
///
/// The gate judges the argv that [`crate::engine::repo_op::action_argv`]
/// renders, and `run_action` re-renders the same line from the same function
/// under the repo lock — so the judged line is the executed line. The kind is
/// re-detected on both sides rather than trusted from the client: a stale UI
/// asking to abort a rebase that has since become a cherry-pick must not send
/// `git rebase --abort`.
#[tauri::command(async)]
pub async fn cmd_repo_operation_action(
    repo_path: String,
    action: OperationAction,
) -> Result<Guarded<String>, IpcError> {
    off_thread(move || {
        // The gate runs inside `run_action_with`, under the repository lock and
        // against the same argv that executes. Detecting and judging out here
        // would let a concurrent abort change the operation in between, so the
        // gate would approve `git rebase --abort` while a cherry-pick abort is
        // what actually ran.
        let (policy, output) =
            crate::engine::repo_op::run_action_with(&repo_path, action, |argv| {
                guard_argv(&repo_path, argv).map_err(CommandError::from)
            })?;
        Ok(Guarded { policy, output })
    })
    .await
}

#[cfg(test)]
#[path = "remote_adv_l1_tests.rs"]
mod adv_l1_tests;
