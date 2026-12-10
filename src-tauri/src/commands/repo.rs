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

/// Which repository snapshot facets a batched refresh should read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RefreshFacet {
    Status,
    Branches,
    Metadata,
    All,
}

/// Optional commit graph parameters bundled into [`cmd_refresh_repo_bundle`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommitGraphBundleRequest {
    pub max_commits: usize,
    pub query: Option<String>,
    pub revision: Option<String>,
    pub skip: Option<usize>,
    pub ref_scope: Option<RefScope>,
    pub known_token: Option<String>,
}

/// Metadata probes bundled into a composite snapshot.
///
/// Each probe degrades independently so a failing tag/stash/operation/fetch
/// probe never fails the surrounding status, branch, or graph read.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoMetadataBundle {
    pub tags: Option<crate::engine::git_reader::TagList>,
    pub tags_failed: bool,
    pub operation: Option<RepoOperation>,
    pub operation_probe_failed: bool,
    pub stash: Option<crate::engine::stash::StashList>,
    pub stash_failed: bool,
    pub fetched_at: Option<i64>,
}

/// Faceted repository snapshot returned by composite open/activate/refresh commands.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RepoSnapshotBundle {
    pub statuses: Option<Vec<FileStatus>>,
    pub branches: Option<Vec<BranchInfo>>,
    pub metadata: Option<RepoMetadataBundle>,
}

/// Composite response for [`cmd_open_or_activate_repo`].
#[derive(Debug, Clone, Serialize)]
pub struct OpenOrActivateRepoPayload {
    pub watch_path: Option<String>,
    pub watch_error: Option<IpcError>,
    pub resolved: Option<ResolvedRepo>,
    pub snapshot: Option<RepoSnapshotBundle>,
}

/// Composite response for [`cmd_refresh_repo_bundle`].
#[derive(Debug, Clone, Serialize)]
pub struct RefreshRepoBundlePayload {
    pub resolved: Option<ResolvedRepo>,
    pub snapshot: RepoSnapshotBundle,
    pub graph: Option<CommitGraphPayload>,
    pub graph_error: Option<IpcError>,
}

/// Resolves a list of repository paths concurrently under a bounded worker pool
/// (capped by [`crate::engine::process::batch_worker_limit`]) and returns
/// per-path `Result<ResolvedRepo, IpcError>` entries in exact input order.
///
/// Each path runs through `run_command_as` independently so a single untrusted
/// (`repository_trust_required`) or missing repository never fails trusted siblings.
pub(crate) fn resolve_repos_batch_sync(
    repo_paths: Vec<String>,
) -> Vec<Result<ResolvedRepo, IpcError>> {
    let total = repo_paths.len();
    if total == 0 {
        return Vec::new();
    }
    if total == 1 {
        let path = &repo_paths[0];
        return vec![crate::ipc_error::run_command_as(
            Some("cmd_resolve_repos_batch"),
            || crate::engine::resolve_repo_git_safe(path),
        )];
    }

    let worker_count = total.min(crate::engine::process::batch_worker_limit());
    let next_index = std::sync::atomic::AtomicUsize::new(0);
    let results: std::sync::Mutex<Vec<Option<Result<ResolvedRepo, IpcError>>>> =
        std::sync::Mutex::new(vec![None; total]);
    let caller = crate::engine::process::read_cancel::CallerScope::capture();

    std::thread::scope(|scope| {
        for _ in 0..worker_count {
            let caller = caller.clone();
            let paths = &repo_paths;
            let next_index = &next_index;
            let results = &results;
            scope.spawn(move || {
                caller.run(|| loop {
                    let idx = next_index.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if idx >= total {
                        break;
                    }
                    let outcome =
                        crate::ipc_error::run_command_as(Some("cmd_resolve_repos_batch"), || {
                            crate::engine::resolve_repo_git_safe(&paths[idx])
                        });
                    if let Ok(mut guard) = results.lock() {
                        guard[idx] = Some(outcome);
                    }
                });
            });
        }
    });

    results
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .into_iter()
        .map(|slot| {
            slot.unwrap_or_else(|| {
                Err(IpcError::from(
                    "repository resolution worker did not produce a result",
                ))
            })
        })
        .collect()
}

/// Resolves a batch of repository paths in one IPC round trip, preserving input
/// order and per-repository trust/availability errors.
#[tauri::command(async)]
pub async fn cmd_resolve_repos_batch(
    repo_paths: Vec<String>,
) -> Result<Vec<Result<ResolvedRepo, IpcError>>, IpcError> {
    off_thread(move || Ok(resolve_repos_batch_sync(repo_paths))).await
}

/// Reads the four metadata probes for an already-validated canonical repository.
///
/// Each probe degrades gracefully on error, matching `loadMetadataFacet` in the
/// frontend.
fn read_metadata_bundle(canonical: &std::path::Path, canonical_str: &str) -> RepoMetadataBundle {
    let caller = crate::engine::process::read_cancel::CallerScope::capture();
    std::thread::scope(|scope| {
        let caller_tags = caller.clone();
        let tags_handle =
            scope.spawn(move || caller_tags.run(|| GitReader::list_tags(canonical_str)));

        let caller_stash = caller.clone();
        let stash_handle =
            scope.spawn(move || caller_stash.run(|| crate::engine::stash::list(canonical_str)));

        let (operation, operation_probe_failed) = match crate::engine::repo_op::detect(canonical) {
            Ok(op) => (op, false),
            Err(_) => (None, true),
        };
        let fetched_at = crate::commands::remote::last_fetch_at_ms(canonical)
            .ok()
            .flatten();

        let (tags, tags_failed) = match tags_handle.join() {
            Ok(Ok(list)) => (Some(list), false),
            _ => (None, true),
        };
        let (stash, stash_failed) = match stash_handle.join() {
            Ok(Ok(list)) => (Some(list), false),
            _ => (None, true),
        };

        RepoMetadataBundle {
            tags,
            tags_failed,
            operation,
            operation_probe_failed,
            stash,
            stash_failed,
            fetched_at,
        }
    })
}

/// Reads the requested snapshot facet for an already-validated canonical path.
fn read_snapshot_bundle(
    watcher: &WatcherState,
    canonical: &std::path::Path,
    canonical_str: &str,
    facet: RefreshFacet,
) -> Result<RepoSnapshotBundle, CommandError> {
    let caller = crate::engine::process::read_cancel::CallerScope::capture();
    match facet {
        RefreshFacet::Status => {
            let statuses =
                crate::watcher::status_through_watch(watcher, canonical_str, false, || {
                    GitReader::get_status(canonical_str)
                })?;
            Ok(RepoSnapshotBundle {
                statuses: Some(statuses),
                branches: None,
                metadata: None,
            })
        }
        RefreshFacet::Branches => {
            let branches = GitReader::list_branches(canonical_str)?;
            Ok(RepoSnapshotBundle {
                statuses: None,
                branches: Some(branches),
                metadata: None,
            })
        }
        RefreshFacet::Metadata => Ok(RepoSnapshotBundle {
            statuses: None,
            branches: None,
            metadata: Some(read_metadata_bundle(canonical, canonical_str)),
        }),
        RefreshFacet::All => std::thread::scope(|scope| {
            let caller_status = caller.clone();
            let status_handle = scope.spawn(move || {
                caller_status.run(|| {
                    crate::watcher::status_through_watch(watcher, canonical_str, false, || {
                        GitReader::get_status(canonical_str)
                    })
                })
            });

            let caller_branches = caller.clone();
            let branches_handle = scope
                .spawn(move || caller_branches.run(|| GitReader::list_branches(canonical_str)));

            let metadata = read_metadata_bundle(canonical, canonical_str);

            let statuses = status_handle
                .join()
                .map_err(|_| CommandError::plain("status reader thread panicked"))??;
            let branches = branches_handle
                .join()
                .map_err(|_| CommandError::plain("branch reader thread panicked"))??;

            Ok(RepoSnapshotBundle {
                statuses: Some(statuses),
                branches: Some(branches),
                metadata: Some(metadata),
            })
        }),
    }
}

/// Runs watch registration, optional `describe_repo`, and optional initial
/// snapshot reads concurrently for a repository validated once up front.
pub(crate) fn open_or_activate_validated<W>(
    watcher: &WatcherState,
    canonical: std::path::PathBuf,
    note_activated: bool,
    include_snapshot: bool,
    include_resolved: bool,
    register_watch_fn: Option<W>,
) -> Result<OpenOrActivateRepoPayload, CommandError>
where
    W: FnOnce(std::path::PathBuf) -> Result<String, CommandError> + Send,
{
    if note_activated {
        crate::engine::git_cli::note_tab_activated_validated(&canonical);
    }

    let canonical_str = canonical.to_string_lossy().into_owned();
    let caller = crate::engine::process::read_cancel::CallerScope::capture();

    std::thread::scope(|scope| {
        let watch_handle = register_watch_fn.map(|run_watch| {
            let caller_watch = caller.clone();
            let canonical_watch = canonical.clone();
            scope.spawn(move || {
                caller_watch.run(|| {
                    crate::ipc_error::run_command_as(Some("cmd_watch_repo"), || {
                        run_watch(canonical_watch)
                    })
                })
            })
        });

        let resolved_handle = if include_resolved {
            let caller_resolved = caller.clone();
            let canonical_resolved = canonical.clone();
            Some(scope.spawn(move || {
                caller_resolved
                    .run(|| crate::engine::git_cli::describe_repo(canonical_resolved).ok())
            }))
        } else {
            None
        };

        let snapshot = if include_snapshot {
            Some(read_snapshot_bundle(
                watcher,
                &canonical,
                &canonical_str,
                RefreshFacet::All,
            )?)
        } else {
            None
        };

        let (watch_path, watch_error) = match watch_handle {
            Some(handle) => match handle.join() {
                Ok(Ok(path)) => (Some(path), None),
                Ok(Err(err)) => (None, Some(err)),
                Err(_) => (None, Some(IpcError::from("watch setup thread panicked"))),
            },
            None => (None, None),
        };

        let resolved = resolved_handle.and_then(|handle| handle.join().ok().flatten());

        Ok(OpenOrActivateRepoPayload {
            watch_path,
            watch_error,
            resolved,
            snapshot,
        })
    })
}

/// Validates a repository once, optionally credits tab activation, registers its
/// filesystem watch, and loads its initial snapshot in parallel in one IPC call.
#[tauri::command(async)]
#[allow(clippy::too_many_arguments)]
pub async fn cmd_open_or_activate_repo(
    app: AppHandle,
    watcher: State<'_, WatcherState>,
    repo_path: String,
    watch_scope: Option<String>,
    register_watch: Option<bool>,
    note_activated: Option<bool>,
    include_snapshot: Option<bool>,
    include_resolved: Option<bool>,
    request_id: Option<String>,
) -> Result<OpenOrActivateRepoPayload, IpcError> {
    let should_watch = register_watch.unwrap_or(true);
    let scope = if should_watch {
        crate::watcher::WatchScope::parse(watch_scope.as_deref())
            .map(Some)
            .map_err(IpcError::from)?
    } else {
        None
    };
    let watcher_state = watcher.inner().clone();
    let read = ReadScope::open(request_id.as_deref());
    off_thread(move || {
        let _cancellable = read.enter();
        let canonical = crate::engine::git_cli::validate_repo_git_safe(&repo_path)?;
        let watch_runner = if should_watch {
            let watch_state = watcher_state.clone();
            let raw_path = repo_path.clone();
            Some(move |canon: std::path::PathBuf| {
                crate::watcher::start_watch_validated(app, &watch_state, raw_path, canon, scope)
            })
        } else {
            None
        };
        open_or_activate_validated(
            &watcher_state,
            canonical,
            note_activated.unwrap_or(false),
            include_snapshot.unwrap_or(true),
            include_resolved.unwrap_or(false),
            watch_runner,
        )
    })
    .await
}

/// Executes the requested hydration facet, optional `describe_repo`, and
/// optional commit graph load concurrently for one validated repository path.
pub(crate) fn refresh_repo_bundle_sync(
    watcher: &WatcherState,
    repo_path: &str,
    facet: RefreshFacet,
    include_resolved: bool,
    graph: Option<CommitGraphBundleRequest>,
) -> Result<RefreshRepoBundlePayload, CommandError> {
    let canonical = crate::engine::git_cli::validate_repo_git_safe(repo_path)?;
    let canonical_str = canonical.to_string_lossy().into_owned();
    let caller = crate::engine::process::read_cancel::CallerScope::capture();

    std::thread::scope(|scope| {
        let graph_handle = graph.map(|req| {
            let caller_graph = caller.clone();
            let graph_path = canonical_str.clone();
            scope.spawn(move || {
                caller_graph.run(|| {
                    crate::ipc_error::run_command_as(Some("cmd_get_commit_graph"), || {
                        crate::commands::commit_graph::commit_graph_page(
                            graph_path,
                            req.max_commits,
                            req.query,
                            req.revision,
                            req.skip,
                            req.ref_scope,
                            req.known_token,
                        )
                    })
                })
            })
        });

        let resolved_handle = if include_resolved {
            let caller_resolved = caller.clone();
            let canonical_resolved = canonical.clone();
            Some(scope.spawn(move || {
                caller_resolved
                    .run(|| crate::engine::git_cli::describe_repo(canonical_resolved).ok())
            }))
        } else {
            None
        };

        let snapshot = read_snapshot_bundle(watcher, &canonical, &canonical_str, facet)?;

        let (graph_payload, graph_error) = match graph_handle.map(|handle| match handle.join() {
            Ok(outcome) => outcome,
            Err(_) => Err(IpcError::from("commit graph reader thread panicked")),
        }) {
            Some(Ok(payload)) => (Some(payload), None),
            Some(Err(err)) => (None, Some(err)),
            None => (None, None),
        };
        let resolved = resolved_handle.and_then(|handle| handle.join().ok().flatten());

        Ok(RefreshRepoBundlePayload {
            resolved,
            snapshot,
            graph: graph_payload,
            graph_error,
        })
    })
}

/// Refreshes a repository's snapshot facet and (optionally) its commit graph
/// concurrently in a single IPC round trip.
#[tauri::command(async)]
pub async fn cmd_refresh_repo_bundle(
    watcher: State<'_, WatcherState>,
    repo_path: String,
    facet: RefreshFacet,
    include_resolved: Option<bool>,
    graph: Option<CommitGraphBundleRequest>,
    request_id: Option<String>,
) -> Result<RefreshRepoBundlePayload, IpcError> {
    let watcher_state = watcher.inner().clone();
    let read = ReadScope::open(request_id.as_deref());
    off_thread(move || {
        let _cancellable = read.enter();
        refresh_repo_bundle_sync(
            &watcher_state,
            &repo_path,
            facet,
            include_resolved.unwrap_or(false),
            graph,
        )
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ipc_error::IpcErrorKind;
    use std::time::Instant;

    fn init_temp_repo(root: &std::path::Path, name: &str) -> std::path::PathBuf {
        let repo = root.join(name);
        std::fs::create_dir_all(&repo).unwrap();
        crate::test_support::git_in(&repo, &["init", "-q", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("README.md"), format!("# {name}\n")).unwrap();
        crate::test_support::git_in(&repo, &["add", "README.md"]);
        crate::test_support::git_in(&repo, &["commit", "-q", "-m", "initial commit"]);
        repo
    }

    #[test]
    fn resolve_repos_batch_preserves_order_and_isolates_trust_and_missing() {
        let dir = tempfile::TempDir::new().unwrap();
        let trusted_a = init_temp_repo(dir.path(), "trusted-a");
        let untrusted = init_temp_repo(dir.path(), "untrusted-b");
        let config_path = untrusted.join(".git/config");
        let mut config_text = std::fs::read_to_string(&config_path).unwrap();
        config_text.push_str("\n[core]\n\thooksPath = elsewhere\n");
        std::fs::write(&config_path, config_text).unwrap();
        // `test_support::git_in` auto-grants trust to temp repos; revoke it so
        // the batch resolver exercises the real `repository_trust_required` path.
        crate::repository_trust::revoke(&untrusted.to_string_lossy()).unwrap();
        let missing = dir.path().join("does-not-exist");
        let trusted_c = init_temp_repo(dir.path(), "trusted-c");

        let inputs = vec![
            trusted_a.to_string_lossy().into_owned(),
            untrusted.to_string_lossy().into_owned(),
            missing.to_string_lossy().into_owned(),
            trusted_c.to_string_lossy().into_owned(),
        ];

        let results = resolve_repos_batch_sync(inputs);
        assert_eq!(results.len(), 4);

        let ok_a = results[0].as_ref().expect("trusted-a should resolve");
        assert_eq!(ok_a.name, "trusted-a");

        let err_untrusted = results[1]
            .as_ref()
            .expect_err("untrusted repo must be refused");
        assert_eq!(err_untrusted.kind, IpcErrorKind::RepositoryTrustRequired);

        assert!(results[2].is_err(), "missing path must fail");

        let ok_c = results[3].as_ref().expect("trusted-c should resolve");
        assert_eq!(ok_c.name, "trusted-c");
    }

    #[test]
    fn open_or_activate_runs_watch_and_snapshot_and_isolates_watch_error() {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = init_temp_repo(dir.path(), "open-activate");
        let canonical = std::fs::canonicalize(&repo).unwrap();
        let watcher = WatcherState::default();

        // Happy path with watch + snapshot + resolved
        let payload = open_or_activate_validated(
            &watcher,
            canonical.clone(),
            true,
            true,
            true,
            Some(|p: std::path::PathBuf| Ok(p.to_string_lossy().into_owned())),
        )
        .expect("open_or_activate should succeed");

        assert!(payload.watch_path.is_some());
        assert!(payload.watch_error.is_none());
        assert_eq!(
            payload.resolved.as_ref().map(|r| r.name.as_str()),
            Some("open-activate")
        );
        let snapshot = payload.snapshot.expect("snapshot should be present");
        assert!(snapshot.statuses.is_some());
        let branches = snapshot.branches.expect("branches should be present");
        assert!(branches.iter().any(|b| b.name == "main"));
        assert!(snapshot.metadata.is_some());

        // Watch failure is isolated and does not abort snapshot reads
        let degraded = open_or_activate_validated(
            &watcher,
            canonical.clone(),
            false,
            true,
            false,
            Some(|_p: std::path::PathBuf| Err(CommandError::from("watch table full"))),
        )
        .expect("watch error must be isolated inside payload");

        assert!(degraded.watch_path.is_none());
        assert!(degraded.watch_error.is_some());
        assert!(degraded.snapshot.is_some());
        assert!(degraded.resolved.is_none());

        // include_snapshot = false skips snapshot reads
        let watch_only = open_or_activate_validated(
            &watcher,
            canonical,
            true,
            false,
            false,
            Some(|p: std::path::PathBuf| Ok(p.to_string_lossy().into_owned())),
        )
        .expect("watch-only activation should succeed");
        assert!(watch_only.watch_path.is_some());
        assert!(watch_only.snapshot.is_none());
    }

    #[test]
    fn refresh_repo_bundle_runs_snapshot_and_graph_concurrently_and_revalidates_token() {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = init_temp_repo(dir.path(), "refresh-bundle");
        // Allow ref mtimes to pass the 3s racily-clean settle window so graph_token is issued.
        std::thread::sleep(std::time::Duration::from_millis(3100));
        let repo_str = repo.to_string_lossy().into_owned();
        let watcher = WatcherState::default();

        let first = refresh_repo_bundle_sync(
            &watcher,
            &repo_str,
            RefreshFacet::All,
            true,
            Some(CommitGraphBundleRequest {
                max_commits: 50,
                query: None,
                revision: None,
                skip: None,
                ref_scope: None,
                known_token: None,
            }),
        )
        .expect("initial bundle refresh should succeed");

        assert!(first.resolved.is_some());
        assert!(first.snapshot.statuses.is_some());
        assert!(first.snapshot.branches.is_some());
        assert!(first.snapshot.metadata.is_some());
        assert!(first.graph_error.is_none());
        let graph = first.graph.expect("commit graph payload should be present");
        assert_eq!(graph.rows.len(), 1);
        let token = graph
            .graph_token
            .clone()
            .expect("graph_token should be populated");
        assert!(!token.is_empty());

        // Second refresh with matching known_token short-circuits graph work
        let second = refresh_repo_bundle_sync(
            &watcher,
            &repo_str,
            RefreshFacet::All,
            false,
            Some(CommitGraphBundleRequest {
                max_commits: 50,
                query: None,
                revision: None,
                skip: None,
                ref_scope: None,
                known_token: Some(token),
            }),
        )
        .expect("revalidated bundle refresh should succeed");

        let graph2 = second.graph.expect("graph payload should be present");
        assert!(
            graph2.unchanged,
            "matching known_token must report unchanged"
        );
    }

    #[test]
    fn refresh_repo_bundle_respects_read_cancellation() {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = init_temp_repo(dir.path(), "cancel-bundle");
        let repo_str = repo.to_string_lossy().into_owned();
        let watcher = WatcherState::default();

        let req_id = "test-cancel-refresh-bundle-1";
        let scope = ReadScope::open(Some(req_id));
        crate::engine::process::read_cancel::cancel(req_id);

        let outcome = {
            let _guard = scope.enter();
            crate::ipc_error::run_command_as(Some("cmd_refresh_repo_bundle"), || {
                refresh_repo_bundle_sync(
                    &watcher,
                    &repo_str,
                    RefreshFacet::All,
                    false,
                    Some(CommitGraphBundleRequest {
                        max_commits: 50,
                        query: None,
                        revision: None,
                        skip: None,
                        ref_scope: None,
                        known_token: None,
                    }),
                )
            })
        };

        let err = outcome.expect_err("pre-cancelled bundle refresh must fail with read_cancelled");
        assert_eq!(err.kind, IpcErrorKind::ReadCancelled);
    }

    #[test]
    fn bench_batched_resolve_24_and_refresh_bundle() {
        let dir = tempfile::TempDir::new().unwrap();
        let paths: Vec<String> = (0..24)
            .map(|i| {
                init_temp_repo(dir.path(), &format!("repo-{i:02}"))
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();

        // 1. 24-repo resolve: serial baseline vs batched
        let serial_start = Instant::now();
        let serial_resolved: Vec<_> = paths
            .iter()
            .map(|p| {
                crate::ipc_error::run_command_as(Some("cmd_resolve_repo"), || {
                    crate::engine::git_cli::resolve_repo_git_safe(p)
                })
            })
            .collect();
        let serial_resolve_ms = serial_start.elapsed().as_secs_f64() * 1000.0;

        let batch_start = Instant::now();
        let batch_resolved = resolve_repos_batch_sync(paths.clone());
        let batch_resolve_ms = batch_start.elapsed().as_secs_f64() * 1000.0;

        assert_eq!(serial_resolved.len(), 24);
        assert_eq!(batch_resolved.len(), 24);
        for (a, b) in serial_resolved.iter().zip(batch_resolved.iter()) {
            assert_eq!(a.as_ref().unwrap().path, b.as_ref().unwrap().path);
        }

        // 2. Active-tab refresh: serial per-command baseline vs batched bundle
        let target = &paths[0];
        let target_path = std::path::Path::new(target);
        let watcher = WatcherState::default();
        let serial_refresh_start = Instant::now();
        let _ = GitReader::get_status(target).unwrap();
        let _ = GitReader::list_branches(target).unwrap();
        let _ = GitReader::list_tags(target).unwrap();
        let _ = crate::engine::repo_op::detect(target_path).unwrap();
        let _ = crate::engine::stash::list(target).unwrap();
        let _ = crate::commands::remote::last_fetch_at_ms(target_path).unwrap();
        let _ = crate::commands::commit_graph::commit_graph_page(
            target.clone(),
            50,
            None,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let serial_refresh_ms = serial_refresh_start.elapsed().as_secs_f64() * 1000.0;

        let bundle_refresh_start = Instant::now();
        let bundled = refresh_repo_bundle_sync(
            &watcher,
            target,
            RefreshFacet::All,
            false,
            Some(CommitGraphBundleRequest {
                max_commits: 50,
                query: None,
                revision: None,
                skip: None,
                ref_scope: None,
                known_token: None,
            }),
        )
        .unwrap();
        let bundle_refresh_ms = bundle_refresh_start.elapsed().as_secs_f64() * 1000.0;
        assert!(bundled.graph.is_some());

        eprintln!(
            "[bench] 24-repo resolve: serial={serial_resolve_ms:.1}ms vs batch={batch_resolve_ms:.1}ms ({:.2}x)",
            serial_resolve_ms / batch_resolve_ms.max(0.01)
        );
        eprintln!(
            "[bench] active-tab refresh (snapshot+graph): serial={serial_refresh_ms:.1}ms vs bundle={bundle_refresh_ms:.1}ms ({:.2}x)",
            serial_refresh_ms / bundle_refresh_ms.max(0.01)
        );
    }
}
