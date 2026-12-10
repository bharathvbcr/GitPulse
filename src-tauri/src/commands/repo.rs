//! Repository resolution, trust grants and filesystem watching.

use super::*;
use crate::ipc_error::CommandError;

#[tauri::command(async)]
pub async fn cmd_resolve_repo(repo_path: String) -> Result<ResolvedRepo, IpcError> {
    // A repository opens in the app on Git and reads alone; an inert one needs no approval.
    off_thread(move || crate::engine::resolve_repo_git_safe(&repo_path)).await
}

/// Per-path result returned by [`cmd_resolve_repos_batch`], preserving input order.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct BatchResolveItem {
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved: Option<ResolvedRepo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<IpcError>,
}

const MAX_BATCH_RESOLVE_WORKERS: usize = 8;

fn resolve_one_for_batch(path: String) -> BatchResolveItem {
    match crate::ipc_error::run_command_as(Some("cmd_resolve_repos_batch"), || {
        crate::engine::resolve_repo_git_safe(&path)
    }) {
        Ok(resolved) => BatchResolveItem {
            path,
            resolved: Some(resolved),
            error: None,
        },
        Err(error) => BatchResolveItem {
            path,
            resolved: None,
            error: Some(error),
        },
    }
}

/// Resolves a list of repository paths in parallel on a bounded worker pool,
/// returning per-path results in input order without letting a single failure
/// (including trust refusals) fail the rest of the batch.
pub fn resolve_repos_batch(repo_paths: Vec<String>) -> Vec<BatchResolveItem> {
    let len = repo_paths.len();
    if len == 0 {
        return Vec::new();
    }
    if len == 1 {
        let path = repo_paths
            .into_iter()
            .next()
            .expect("single-element vector has one item");
        return vec![resolve_one_for_batch(path)];
    }

    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(4)
        .min(MAX_BATCH_RESOLVE_WORKERS)
        .min(len);
    let next = std::sync::atomic::AtomicUsize::new(0);
    let slots: Vec<std::sync::Mutex<Option<BatchResolveItem>>> =
        (0..len).map(|_| std::sync::Mutex::new(None)).collect();

    std::thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| loop {
                let idx = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if idx >= len {
                    break;
                }
                let item = resolve_one_for_batch(repo_paths[idx].clone());
                *slots[idx]
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(item);
            });
        }
    });

    slots
        .into_iter()
        .zip(repo_paths)
        .map(|(slot, path)| {
            slot.into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .unwrap_or_else(|| BatchResolveItem {
                    path,
                    resolved: None,
                    error: Some(IpcError::from("Repository resolution did not complete")),
                })
        })
        .collect()
}

/// Resolves multiple persisted repository paths in one IPC round trip using a
/// bounded worker pool, preserving input order and per-repository trust checks.
#[tauri::command(async)]
pub async fn cmd_resolve_repos_batch(
    repo_paths: Vec<String>,
) -> Result<Vec<BatchResolveItem>, IpcError> {
    off_thread(move || Ok(resolve_repos_batch(repo_paths))).await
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

    fn init_inert_repo(dir: &std::path::Path) {
        std::fs::create_dir_all(dir.join(".git/objects")).unwrap();
        std::fs::create_dir_all(dir.join(".git/refs/heads")).unwrap();
        std::fs::write(dir.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::write(
            dir.join(".git/config"),
            "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
        )
        .unwrap();
    }

    fn init_untrusted_repo(dir: &std::path::Path) {
        init_inert_repo(dir);
        std::fs::write(
            dir.join(".git/config"),
            "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tfsmonitor = /bin/true\n",
        )
        .unwrap();
    }

    #[test]
    fn resolve_repos_batch_handles_empty_input() {
        assert!(resolve_repos_batch(Vec::new()).is_empty());
    }

    #[test]
    fn resolve_repos_batch_preserves_order_and_isolates_trust_and_missing_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let repo_a = tmp.path().join("alpha");
        let repo_b = tmp.path().join("beta");
        let untrusted = tmp.path().join("untrusted");
        let missing = tmp.path().join("missing");

        init_inert_repo(&repo_a);
        init_inert_repo(&repo_b);
        init_untrusted_repo(&untrusted);

        let inputs = vec![
            repo_a.to_string_lossy().into_owned(),
            untrusted.to_string_lossy().into_owned(),
            missing.to_string_lossy().into_owned(),
            repo_b.to_string_lossy().into_owned(),
        ];

        let results =
            tauri::async_runtime::block_on(cmd_resolve_repos_batch(inputs.clone())).unwrap();
        assert_eq!(results.len(), 4);
        assert_eq!(
            results.iter().map(|r| r.path.clone()).collect::<Vec<_>>(),
            inputs
        );

        // Alpha succeeded.
        assert!(results[0].error.is_none());
        let resolved_a = results[0].resolved.as_ref().expect("alpha resolved");
        assert_eq!(resolved_a.name, "alpha");
        assert!(!resolved_a.is_bare);

        // Untrusted returned a structured RepositoryTrustRequired error without failing the batch.
        assert!(results[1].resolved.is_none());
        let trust_err = results[1]
            .error
            .as_ref()
            .expect("untrusted repo should return error");
        assert_eq!(trust_err.kind, IpcErrorKind::RepositoryTrustRequired);

        // Missing path returned an unclassified error without failing beta.
        assert!(results[2].resolved.is_none());
        let missing_err = results[2]
            .error
            .as_ref()
            .expect("missing repo should return error");
        assert_eq!(missing_err.kind, IpcErrorKind::Unclassified);

        // Beta succeeded in its original slot.
        assert!(results[3].error.is_none());
        let resolved_b = results[3].resolved.as_ref().expect("beta resolved");
        assert_eq!(resolved_b.name, "beta");
        assert!(!resolved_b.is_bare);
    }
}
