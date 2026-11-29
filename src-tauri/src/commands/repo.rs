//! Repository resolution, trust grants and filesystem watching.

use super::*;
use crate::ipc_error::CommandError;

#[tauri::command(async)]
pub async fn cmd_resolve_repo(repo_path: String) -> Result<ResolvedRepo, IpcError> {
    // A repository opens in the app on Git and reads alone; an inert one needs no approval.
    off_thread(move || crate::engine::resolve_repo_git_safe(&repo_path)).await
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
#[tauri::command(async)]
pub async fn cmd_grant_trusted_folder(
    path: String,
    expected_identity: String,
) -> Result<bool, IpcError> {
    off_thread(move || {
        match crate::repository_trust::folder::grant_confirmed_as(
            &path,
            &expected_identity,
            crate::repository_trust::GrantSource::Desktop,
            &crate::desktop::confirm::native,
        ) {
            Ok(()) => Ok(true),
            // Closing the dialog is an answer, not a failure: false, and nothing is recorded.
            Err(e) if e == crate::repository_trust::folder::NOT_CONFIRMED => Ok(false),
            Err(e) => Err(e),
        }
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_list_trusted_folders(
) -> Result<Vec<crate::repository_trust::folder::FolderListing>, IpcError> {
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
    // start_watch shells out to git (validate_repo, resolve_git_dir/common
    // dir) and installs OS watches — the same blocking profile as every other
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
