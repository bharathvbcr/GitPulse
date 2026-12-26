// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Repository resolution, trust grants and filesystem watching.

use super::*;
use crate::ipc_error::{CommandError, IpcErrorKind};
use serde::Serialize;

/// Per-path outcome returned by [`cmd_resolve_repo_paths_batch`].
///
/// Mirrors `BatchResolvedRepoItem` in `src/lib/repos/storeTypes.ts` field for
/// field (checked by `scripts/check-coverage-types.mjs`).
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchResolvedRepoItem {
    pub input_path: String,
    pub ok: bool,
    pub resolved: Option<ResolvedRepo>,
    pub error: Option<String>,
    pub error_kind: Option<IpcErrorKind>,
}

/// Resolves a batch of repository paths in parallel on a bounded worker pool
/// while preserving input order and per-path trust/error classification.
pub fn resolve_repo_paths_batch(repo_paths: Vec<String>) -> Vec<BatchResolvedRepoItem> {
    if repo_paths.is_empty() {
        return Vec::new();
    }
    let worker_count = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(8)
        .min(repo_paths.len());
    let next_index = std::sync::atomic::AtomicUsize::new(0);
    let results: Vec<std::sync::Mutex<Option<BatchResolvedRepoItem>>> = (0..repo_paths.len())
        .map(|_| std::sync::Mutex::new(None))
        .collect();

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            let paths = &repo_paths;
            let next = &next_index;
            let slots = &results;
            scope.spawn(move || loop {
                let idx = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if idx >= paths.len() {
                    break;
                }
                let input_path = paths[idx].clone();
                let item = match crate::engine::resolve_repo_git_safe(&input_path) {
                    Ok(resolved) => BatchResolvedRepoItem {
                        input_path,
                        ok: true,
                        resolved: Some(resolved),
                        error: None,
                        error_kind: None,
                    },
                    Err(err) => {
                        let error_kind = err.kind();
                        BatchResolvedRepoItem {
                            input_path,
                            ok: false,
                            resolved: None,
                            error: Some(err.into_message()),
                            error_kind: Some(error_kind),
                        }
                    }
                };
                if let Ok(mut slot) = slots[idx].lock() {
                    *slot = Some(item);
                }
            });
        }
    });

    results
        .into_iter()
        .zip(repo_paths)
        .map(|(slot, input_path)| {
            slot.into_inner()
                .ok()
                .flatten()
                .unwrap_or_else(|| BatchResolvedRepoItem {
                    input_path,
                    ok: false,
                    resolved: None,
                    error: Some(
                        "Repository resolution worker did not produce a result".to_string(),
                    ),
                    error_kind: Some(IpcErrorKind::Unclassified),
                })
        })
        .collect()
}

#[tauri::command(async)]
pub async fn cmd_resolve_repo(repo_path: String) -> Result<ResolvedRepo, IpcError> {
    // A repository opens in the app on Git and reads alone; an inert one needs no approval.
    let resolved = off_thread(move || crate::engine::resolve_repo_git_safe(&repo_path)).await?;
    spawn_background_trailer_hydration(resolved.path.clone());
    Ok(resolved)
}

/// Resolves multiple deferred background repository paths in parallel off the
/// main thread in one IPC call.
#[tauri::command(async)]
pub async fn cmd_resolve_repo_paths_batch(
    repo_paths: Vec<String>,
) -> Result<Vec<BatchResolvedRepoItem>, IpcError> {
    off_thread(move || Ok::<_, CommandError>(resolve_repo_paths_batch(repo_paths))).await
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

/// Makes a folder that is not in a Git repository one, after the person agreed
/// to it. Returns its canonical path; it is not trusted by this.
#[tauri::command(async)]
pub async fn cmd_init_repo(dir_path: String) -> Result<String, IpcError> {
    off_thread(move || {
        crate::engine::process::mark_user_action(&dir_path);
        GitWriter::init_repo(&dir_path)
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

/// Emitted when a repository's Waylode hook folder leaves hooks missing or out
/// of date until the person acts, with what to do. Once per repository and launch.
const GIT_HOOKS_LOST_EVENT: &str = "git-hooks-lost";

#[derive(Clone, serde::Serialize)]
struct GitHooksLost {
    path: String,
    problem: String,
}

fn tell_of_lost_hooks_in_background(app: AppHandle, repo_path: &str) {
    use tauri::Emitter as _;
    static TOLD: std::sync::Mutex<std::collections::BTreeSet<String>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let path = repo_path.to_string();
    let spawned = crate::supervisor::spawn_one_of_many(
        "settle-hooks-folder",
        "Git hook folder check",
        move || {
            let Some(problem) =
                crate::hooks::pre_push::settle_opened_repo(std::path::Path::new(&path))
            else {
                return;
            };
            let first = TOLD
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(path.clone());
            if first {
                if let Err(error) = app.emit(GIT_HOOKS_LOST_EVENT, GitHooksLost { path, problem }) {
                    log::warn!(target: "hooks", "{GIT_HOOKS_LOST_EVENT} was not sent: {error}");
                }
            }
        },
    );
    if let Err(error) = spawned {
        log::warn!(target: "hooks", "the Git hook folder was not checked: {error}");
    }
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
    let hooks_app = app.clone();
    off_thread(move || {
        let canonical = start_watch(app, &watcher_state, repo_path, scope)?;
        // A repository is watched when it is opened. This does not wait for it.
        crate::engine::worktree::settle_removals_in_background(&canonical);
        tell_of_lost_hooks_in_background(hooks_app, &canonical);
        Ok(canonical)
    })
    .await
}

#[tauri::command(async)]
pub async fn cmd_unwatch_repo(
    state: State<'_, WatcherState>,
    repo_path: String,
) -> Result<(), IpcError> {
    if let Ok(mut cache) = crate::graph::global_graph_cache().lock() {
        cache.evict_repo(&repo_path);
    }
    let watcher_state = state.inner().clone();
    off_thread(move || unwatch(&watcher_state, repo_path).map_err(CommandError::from)).await
}
