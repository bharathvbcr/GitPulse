//! Repository resolution, trust grants and filesystem watching.

use super::*;
use crate::ipc_error::CommandError;

/// Upper bound on concurrent blocking-pool workers inside [`cmd_resolve_repos_batch`].
///
/// Caps simultaneous `resolve_repo_git_safe` executions so restoring a large
/// workspace (up to `MAX_OPEN_TABS = 1000`) cannot saturate Tokio's blocking
/// pool or exhaust `RLIMIT_NOFILE` if multiple repositories fall back to
/// `git rev-parse`.
pub(crate) const BATCH_RESOLVE_CONCURRENCY: usize = 8;

#[tauri::command(async)]
pub async fn cmd_resolve_repo(repo_path: String) -> Result<ResolvedRepo, IpcError> {
    // A repository opens in the app on Git and reads alone; an inert one needs no approval.
    off_thread(move || crate::engine::resolve_repo_git_safe(&repo_path)).await
}

/// Resolves a batch of repository paths in one IPC round trip, preserving input
/// order and each failed item's structured [`IpcError`] kind (such as
/// `repository_trust_required`).
#[tauri::command(async)]
pub async fn cmd_resolve_repos_batch(
    repo_paths: Vec<String>,
) -> Result<Vec<Result<ResolvedRepo, IpcError>>, IpcError> {
    resolve_repos_batch_with(
        repo_paths,
        BATCH_RESOLVE_CONCURRENCY,
        crate::engine::resolve_repo_git_safe,
    )
    .await
}

async fn resolve_repos_batch_with<F>(
    repo_paths: Vec<String>,
    max_concurrency: usize,
    resolve_one: F,
) -> Result<Vec<Result<ResolvedRepo, IpcError>>, IpcError>
where
    F: Fn(&str) -> Result<ResolvedRepo, CommandError> + Send + Sync + 'static,
{
    let total = repo_paths.len();
    if total == 0 {
        return Ok(Vec::new());
    }
    let worker_count = total.min(max_concurrency.max(1));
    let paths = std::sync::Arc::new(repo_paths);
    let next_index = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let resolver = std::sync::Arc::new(resolve_one);

    let mut handles = Vec::with_capacity(worker_count);
    for _ in 0..worker_count {
        let paths = std::sync::Arc::clone(&paths);
        let next_index = std::sync::Arc::clone(&next_index);
        let resolver = std::sync::Arc::clone(&resolver);
        handles.push(off_thread_for("cmd_resolve_repos_batch", move || {
            let mut local = Vec::new();
            loop {
                let idx = next_index.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if idx >= paths.len() {
                    break;
                }
                let outcome =
                    crate::ipc_error::run_command_as(Some("cmd_resolve_repos_batch"), || {
                        resolver(&paths[idx])
                    });
                local.push((idx, outcome));
            }
            Ok(local)
        }));
    }

    let chunks = futures_util::future::try_join_all(handles).await?;
    let mut ordered: Vec<Option<Result<ResolvedRepo, IpcError>>> = vec![None; total];
    for chunk in chunks {
        for (idx, outcome) in chunk {
            ordered[idx] = Some(outcome);
        }
    }
    Ok(ordered
        .into_iter()
        .map(|slot| slot.expect("every batch index is visited exactly once"))
        .collect())
}

#[tauri::command(async)]
pub async fn cmd_repository_trust(
    repo_path: String,
) -> Result<crate::repository_trust::TrustPreview, IpcError> {
    off_thread(move || crate::repository_trust::inspect(&repo_path)).await
}

#[tauri::command(async)]
pub async fn cmd_grant_repository_trust(
    repo_path: String,
    expected_identity: String,
) -> Result<(), IpcError> {
    off_thread(move || {
        crate::repository_trust::grant_confirmed(
            &repo_path,
            &expected_identity,
            &crate::desktop::confirm::native,
        )
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_revoke_repository_trust(repo_path: String) -> Result<(), IpcError> {
    off_thread(move || crate::repository_trust::revoke(&repo_path)).await
}

/// What a folder would be trusted as, read before the person is asked.
#[tauri::command(async)]
pub async fn cmd_inspect_trusted_folder(
    path: String,
) -> Result<crate::repository_trust::folder::FolderPreview, IpcError> {
    off_thread(move || crate::repository_trust::folder::inspect(&path)).await
}

/// Trusts a folder: every repository inside it, including ones added later.
/// Raised from Rust behind the native confirmation, like a repository grant, so
/// script that reaches the IPC bridge cannot skip the question.
///
/// `Ok(false)` is the person not confirming (or a dialog that could not be
/// drawn): nothing was granted, which is an answer and not a fault. Every other
/// refusal stays an error.
#[tauri::command(async)]
pub async fn cmd_grant_trusted_folder(
    path: String,
    expected_identity: String,
) -> Result<bool, IpcError> {
    off_thread(move || {
        crate::repository_trust::folder::grant_confirmed_outcome(
            &path,
            &expected_identity,
            crate::repository_trust::GrantSource::Desktop,
            &crate::desktop::confirm::native,
        )
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_list_trusted_folders(
) -> Result<crate::repository_trust::folder::FolderList, IpcError> {
    off_thread(crate::repository_trust::folder::list_all).await
}

#[tauri::command(async)]
pub async fn cmd_revoke_trusted_folder(path: String) -> Result<(), IpcError> {
    off_thread(move || crate::repository_trust::folder::revoke(&path)).await
}

#[tauri::command(async)]
pub async fn cmd_watch_repo(
    app: AppHandle,
    state: State<'_, WatcherState>,
    repo_path: String,
    scope: Option<String>,
) -> Result<String, IpcError> {
    // Absent is `narrow`, the default; `whole` is the whole-worktree scope and
    // anything else is refused. The scope last asked for is what a live watch
    // compares against, so repeating the same one changes nothing and a
    // different one re-registers it.
    let scope = crate::watcher::WatchScope::parse(scope.as_deref())
        .map(Some)
        .map_err(IpcError::from)?;
    // start_watch shells out to git (the Git-read admission, resolve_git_dir/
    // common dir) and installs OS watches — the same blocking profile as every other
    // reader command, so it belongs on the blocking pool rather than an async
    // worker thread. WatcherState is an Arc-backed Clone; snapshot it so the
    // 'static closure does not borrow the request-scoped State.
    let watcher_state = state.inner().clone();
    off_thread(move || start_watch(app, &watcher_state, repo_path, scope)).await
}

#[tauri::command(async)]
pub async fn cmd_unwatch_repo(
    state: State<'_, WatcherState>,
    repo_path: String,
) -> Result<(), IpcError> {
    let watcher_state = state.inner().clone();
    off_thread(move || unwatch(&watcher_state, repo_path).map_err(CommandError::from)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc_error::IpcErrorKind;
    use crate::procguard::LockedSpawn;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    fn init_git_repo() -> tempfile::TempDir {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let status = std::process::Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(dir.path())
            .status_locked()
            .expect("git init");
        assert!(status.success());
        dir
    }

    #[test]
    fn batch_resolve_empty_input_returns_empty_vec() {
        let outcomes = tauri::async_runtime::block_on(cmd_resolve_repos_batch(Vec::new()))
            .expect("empty batch succeeds");
        assert!(outcomes.is_empty());
    }

    #[test]
    fn batch_resolve_preserves_order_and_trust_refusal_fidelity() {
        let valid_first = init_git_repo();
        let untrusted = init_git_repo();
        crate::test_support::name_a_program(untrusted.path());
        let missing_dir = tempfile::TempDir::new().expect("tempdir");
        let missing_path = missing_dir.path().join("does-not-exist");
        let valid_last = init_git_repo();

        let paths = vec![
            valid_first.path().to_string_lossy().into_owned(),
            untrusted.path().to_string_lossy().into_owned(),
            missing_path.to_string_lossy().into_owned(),
            valid_last.path().to_string_lossy().into_owned(),
        ];

        let outcomes = tauri::async_runtime::block_on(cmd_resolve_repos_batch(paths))
            .expect("batch command succeeds");
        assert_eq!(outcomes.len(), 4);

        let first = outcomes[0].as_ref().expect("first valid repo resolves");
        assert_eq!(
            std::path::Path::new(&first.path),
            valid_first.path().canonicalize().expect("canonical first")
        );

        let refused = outcomes[1].as_ref().expect_err("untrusted repo is refused");
        assert_eq!(refused.kind, IpcErrorKind::RepositoryTrustRequired);
        let wire = serde_json::to_value(&outcomes[1]).expect("serializes");
        assert_eq!(wire["Err"]["kind"], "repository_trust_required");

        let missing = outcomes[2].as_ref().expect_err("missing repo fails");
        assert_eq!(missing.kind, IpcErrorKind::Unclassified);

        let last = outcomes[3].as_ref().expect("last valid repo resolves");
        assert_eq!(
            std::path::Path::new(&last.path),
            valid_last.path().canonicalize().expect("canonical last")
        );
    }

    #[test]
    fn batch_resolve_bounds_concurrent_workers_and_preserves_order() {
        let active = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let limit = 4usize;
        let total = 32usize;
        let inputs: Vec<String> = (0..total).map(|i| format!("/repo/{i}")).collect();

        let active_clone = Arc::clone(&active);
        let peak_clone = Arc::clone(&peak);
        let outcomes = tauri::async_runtime::block_on(resolve_repos_batch_with(
            inputs.clone(),
            limit,
            move |path| {
                let current = active_clone.fetch_add(1, Ordering::SeqCst) + 1;
                peak_clone.fetch_max(current, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(5));
                active_clone.fetch_sub(1, Ordering::SeqCst);
                if path.ends_with("/7") {
                    return Err(CommandError::typed(
                        IpcErrorKind::RepositoryTrustRequired,
                        "REPOSITORY_TRUST_REQUIRED",
                    ));
                }
                Ok(ResolvedRepo {
                    path: path.to_string(),
                    name: path.rsplit('/').next().unwrap_or("repo").to_string(),
                    is_bare: false,
                    common_dir: Some(format!("{path}/.git")),
                })
            },
        ))
        .expect("bounded batch resolves");

        assert_eq!(outcomes.len(), total);
        assert_eq!(active.load(Ordering::SeqCst), 0);
        let observed_peak = peak.load(Ordering::SeqCst);
        assert!(
            observed_peak <= limit,
            "peak concurrency {observed_peak} exceeded bound {limit}"
        );
        assert!(
            observed_peak > 1,
            "expected concurrent execution across workers, observed peak {observed_peak}"
        );

        for (i, outcome) in outcomes.iter().enumerate() {
            if i == 7 {
                let err = outcome.as_ref().expect_err("index 7 refused");
                assert_eq!(err.kind, IpcErrorKind::RepositoryTrustRequired);
            } else {
                let repo = outcome.as_ref().expect("valid index");
                assert_eq!(repo.path, inputs[i]);
            }
        }
    }
}
