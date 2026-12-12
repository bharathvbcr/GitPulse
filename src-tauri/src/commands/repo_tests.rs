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
