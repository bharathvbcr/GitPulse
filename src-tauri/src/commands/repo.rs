//! Repository resolution, trust grants and filesystem watching.

use super::*;
use crate::engine::{resolve_repo_batch_entry, BatchResolveEntry, BatchResolveError};
use crate::ipc_error::{CommandError, IpcErrorKind};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};

/// Maximum concurrent blocking-pool workers for `cmd_resolve_repos_batch`.
/// Keeps large workspace reconciliations fast without saturating Tauri's
/// blocking thread pool or starving interactive commands.
const RESOLVE_BATCH_CONCURRENCY: usize = 4;

#[tauri::command(async)]
pub async fn cmd_resolve_repo(repo_path: String) -> Result<ResolvedRepo, IpcError> {
    // A repository opens in the app on Git and reads alone; an inert one needs no approval.
    off_thread(move || crate::engine::resolve_repo_git_safe(&repo_path)).await
}

/// Validates and resolves a batch of repository paths on the blocking pool with
/// bounded concurrency (`RESOLVE_BATCH_CONCURRENCY`), preferring filesystem
/// `.git` metadata inspection over `git rev-parse` via `resolve_repo_git_safe`.
/// Results are returned in exact input order so the frontend can reconcile
/// parked tabs in a single IPC round-trip.
#[tauri::command(async)]
pub async fn cmd_resolve_repos_batch(
    repo_paths: Vec<String>,
) -> Result<Vec<BatchResolveEntry>, IpcError> {
    let total = repo_paths.len();
    if total == 0 {
        return Ok(Vec::new());
    }
    let worker_count = total.min(RESOLVE_BATCH_CONCURRENCY);
    let paths = Arc::new(repo_paths);
    let cursor = Arc::new(AtomicUsize::new(0));
    let mut handles = Vec::with_capacity(worker_count);

    for _ in 0..worker_count {
        let paths = Arc::clone(&paths);
        let cursor = Arc::clone(&cursor);
        handles.push(tauri::async_runtime::spawn(off_thread(move || {
            let mut local = Vec::new();
            loop {
                let idx = cursor.fetch_add(1, Ordering::Relaxed);
                if idx >= paths.len() {
                    break;
                }
                local.push((idx, resolve_repo_batch_entry(paths[idx].clone())));
            }
            Ok::<Vec<(usize, BatchResolveEntry)>, CommandError>(local)
        })));
    }

    let mut ordered: Vec<Option<BatchResolveEntry>> = vec![None; total];
    for handle in handles {
        let batch = handle
            .await
            .map_err(|e| IpcError::from(format!("batch resolve worker failed: {e}")))??;
        for (idx, entry) in batch {
            ordered[idx] = Some(entry);
        }
    }

    Ok(ordered
        .into_iter()
        .enumerate()
        .map(|(idx, entry)| {
            entry.unwrap_or_else(|| BatchResolveEntry {
                input_path: paths[idx].clone(),
                resolved: None,
                error: Some(BatchResolveError {
                    kind: IpcErrorKind::Unclassified,
                    message: "Batch resolve entry missing".into(),
                    missing: false,
                }),
            })
        })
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
    patch_sessions: State<'_, crate::engine::patch_session::PatchSessionStore>,
    repo_path: String,
) -> Result<(), IpcError> {
    let watcher_state = state.inner().clone();
    let patch_store = patch_sessions.inner().clone();
    off_thread(move || {
        patch_store.expire_for_repo(&repo_path);
        unwatch(&watcher_state, repo_path).map_err(CommandError::from)
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::CommandExtLocked;
    use std::process::Command;

    fn init_repo(dir: &std::path::Path) {
        let status = Command::new("git")
            .args(["init", "-b", "main"])
            .current_dir(dir)
            .status_locked()
            .expect("git init");
        assert!(status.success());
    }

    #[test]
    fn batch_resolve_empty_input_returns_empty() {
        let result = tauri::async_runtime::block_on(cmd_resolve_repos_batch(Vec::new()))
            .expect("empty batch succeeds");
        assert!(result.is_empty());
    }

    #[test]
    fn batch_resolve_handles_standard_worktree_bare_missing_and_untrusted() {
        let root = tempfile::TempDir::new().expect("tempdir");

        // Standard repository
        let standard = root.path().join("standard");
        std::fs::create_dir_all(&standard).expect("create standard");
        init_repo(&standard);
        assert!(Command::new("git")
            .args(["config", "user.email", "test@example.com"])
            .current_dir(&standard)
            .status_locked()
            .expect("config email")
            .success());
        assert!(Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(&standard)
            .status_locked()
            .expect("config name")
            .success());
        assert!(Command::new("git")
            .args(["commit", "--allow-empty", "-m", "init"])
            .current_dir(&standard)
            .status_locked()
            .expect("initial commit")
            .success());

        // Linked worktree of standard repository
        let worktree = root.path().join("wt-feature");
        assert!(Command::new("git")
            .args([
                "worktree",
                "add",
                "-b",
                "feature",
                worktree.to_str().unwrap()
            ])
            .current_dir(&standard)
            .status_locked()
            .expect("worktree add")
            .success());

        // Bare repository
        let bare = root.path().join("bare.git");
        std::fs::create_dir_all(&bare).expect("create bare");
        assert!(Command::new("git")
            .args(["init", "--bare"])
            .current_dir(&bare)
            .status_locked()
            .expect("git init --bare")
            .success());

        // Missing checkout
        let missing = root.path().join("deleted-checkout");

        // Untrusted repository (names an external program in git config)
        let untrusted = root.path().join("untrusted");
        std::fs::create_dir_all(&untrusted).expect("create untrusted");
        init_repo(&untrusted);
        crate::test_support::name_a_program(&untrusted);

        let inputs = vec![
            standard.to_string_lossy().into_owned(),
            worktree.to_string_lossy().into_owned(),
            bare.to_string_lossy().into_owned(),
            missing.to_string_lossy().into_owned(),
            untrusted.to_string_lossy().into_owned(),
        ];

        let results =
            tauri::async_runtime::block_on(cmd_resolve_repos_batch(inputs.clone())).expect("batch");
        assert_eq!(results.len(), 5);
        for (i, input) in inputs.iter().enumerate() {
            assert_eq!(&results[i].input_path, input);
        }

        // Standard repo
        let std_res = results[0].resolved.as_ref().expect("standard resolved");
        assert!(!std_res.is_bare);
        assert_eq!(std_res.name, "standard");
        assert!(std_res.common_dir.is_some());

        // Linked worktree shares common_dir with standard repo
        let wt_res = results[1].resolved.as_ref().expect("worktree resolved");
        assert!(!wt_res.is_bare);
        assert_eq!(wt_res.name, "wt-feature");
        assert_eq!(wt_res.common_dir, std_res.common_dir);

        // Bare repo
        let bare_res = results[2].resolved.as_ref().expect("bare resolved");
        assert!(bare_res.is_bare);
        assert_eq!(bare_res.name, "bare.git");

        // Missing checkout
        assert!(results[3].resolved.is_none());
        let missing_err = results[3].error.as_ref().expect("missing error");
        assert!(missing_err.missing);
        assert_eq!(missing_err.kind, IpcErrorKind::Unclassified);

        // Untrusted repo
        assert!(results[4].resolved.is_none());
        let trust_err = results[4].error.as_ref().expect("trust error");
        assert!(!trust_err.missing);
        assert_eq!(trust_err.kind, IpcErrorKind::RepositoryTrustRequired);
    }

    #[test]
    fn batch_resolve_preserves_order_for_100_paths() {
        let root = tempfile::TempDir::new().expect("tempdir");
        let repo = root.path().join("repo");
        std::fs::create_dir_all(&repo).expect("create repo");
        init_repo(&repo);
        let repo_str = repo.to_string_lossy().into_owned();

        let inputs: Vec<String> = (0..100)
            .map(|i| {
                if i % 5 == 0 {
                    root.path()
                        .join(format!("missing-{i}"))
                        .to_string_lossy()
                        .into_owned()
                } else {
                    repo_str.clone()
                }
            })
            .collect();

        let results =
            tauri::async_runtime::block_on(cmd_resolve_repos_batch(inputs.clone())).expect("batch");
        assert_eq!(results.len(), 100);
        for (i, entry) in results.iter().enumerate() {
            assert_eq!(entry.input_path, inputs[i]);
            if i % 5 == 0 {
                assert!(entry.resolved.is_none());
                assert!(entry.error.as_ref().expect("missing err").missing);
            } else {
                let resolved = entry.resolved.as_ref().expect("resolved");
                assert_eq!(resolved.name, "repo");
                assert!(!resolved.is_bare);
            }
        }
    }
}
