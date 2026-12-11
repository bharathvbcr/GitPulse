//! Integration tests for the dedicated PR ref mirror (`refs/waylode/pr/<remote>/*`)
//! and persistent SQLite WAL `patch-id` index (`pr_patch_index.v1.sqlite`).

use waylode_lib::procguard::LockedSpawn;
mod common;

use serde_json::json;
use std::path::Path;
use std::process::Command;
use waylode_lib::analyzer::CommitFilter;
use waylode_lib::commands::{assemble_commit_graph, GraphNotes};
use waylode_lib::engine::pr_patch_index::{
    cluster_mirrored_prs_with_store_path, sync_pr_refs, PrClusterKind, PrIndexStorageBackend,
    PR_PATCH_INDEX_FILE_NAME,
};
use waylode_lib::engine::GitReader;
use waylode_lib::github::forge::ForgeKind;
use waylode_lib::graph::{
    hidden_ref_warning, list_ref_decorations, probe_hidden_history, RefScope,
};
use waylode_lib::mcp::{process_request, Era, JsonRpcRequest};

fn solve(repo: &str, scope: RefScope) -> waylode_lib::commands::CommitGraphPayload {
    let commits =
        GitReader::read_commit_history_paged(repo, 0, 500, None, None, scope).expect("history");
    let refs = list_ref_decorations(repo, scope).expect("refs").decorations;
    let head = GitReader::head_id(repo).ok();
    assemble_commit_graph(
        commits,
        500,
        &CommitFilter::default(),
        refs,
        Some("main"),
        head,
        GraphNotes::default(),
    )
}

fn git_env(dir: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> String {
    common::unmetered_spawns();
    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Alice")
        .env("GIT_AUTHOR_EMAIL", "alice@example.com")
        .env("GIT_COMMITTER_NAME", "Alice")
        .env("GIT_COMMITTER_EMAIL", "alice@example.com")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z");
    for &(k, v) in extra_env {
        cmd.env(k, v);
    }
    let out = cmd
        .output_locked()
        .unwrap_or_else(|e| panic!("git {args:?} failed to spawn: {e}"));
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    if args.first() == Some(&"init") && !args.contains(&"--bare") {
        common::trust_repo(dir);
    }
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn git(dir: &Path, args: &[&str]) -> String {
    git_env(dir, args, &[])
}

#[test]
fn batch_sync_mirrors_over_50_github_and_gitlab_prs_without_touching_fetch_head_or_remotes() {
    let scratch = tempfile::tempdir().expect("tempdir");
    let bare_gh = scratch.path().join("remote-gh.git");
    let bare_gl = scratch.path().join("remote-gl.git");
    let seed = scratch.path().join("seed");
    let local = scratch.path().join("local");
    std::fs::create_dir_all(&bare_gh).unwrap();
    std::fs::create_dir_all(&bare_gl).unwrap();
    std::fs::create_dir_all(&seed).unwrap();
    std::fs::create_dir_all(&local).unwrap();

    git(&bare_gh, &["init", "--bare", "."]);
    git(&bare_gl, &["init", "--bare", "."]);

    git(&seed, &["init", "--initial-branch=main", "."]);
    std::fs::write(seed.join("base.txt"), "base line\n").unwrap();
    git(&seed, &["add", "base.txt"]);
    git(&seed, &["commit", "-m", "initial base"]);
    let base_sha = git(&seed, &["rev-parse", "HEAD"]);

    git(
        &seed,
        &["remote", "add", "gh", bare_gh.to_str().expect("utf8")],
    );
    git(
        &seed,
        &["remote", "add", "gl", bare_gl.to_str().expect("utf8")],
    );
    git(&seed, &["push", "gh", "main:refs/heads/main"]);
    git(&seed, &["push", "gl", "main:refs/heads/main"]);

    // Create 55 PR commits and push them to refs/pull/1..55/head on bare_gh
    // using a single batch update-ref on the bare repo after pushing one pack.
    git(&seed, &["checkout", "-b", "pr-work", &base_sha]);
    let mut pr_shas = Vec::new();
    for i in 1..=55usize {
        std::fs::write(seed.join("base.txt"), format!("base line\npr {i}\n")).unwrap();
        git(&seed, &["add", "base.txt"]);
        git(&seed, &["commit", "-m", &format!("PR #{i}")]);
        let sha = git(&seed, &["rev-parse", "HEAD"]);
        pr_shas.push((i, sha));
        git(&seed, &["reset", "--hard", &base_sha]);
    }
    let gh_refspecs: Vec<String> = pr_shas
        .iter()
        .map(|(i, sha)| format!("{sha}:refs/pull/{i}/head"))
        .collect();
    let mut push_args = vec!["push", "gh"];
    push_args.extend(gh_refspecs.iter().map(String::as_str));
    git(&seed, &push_args);

    let gl_refspecs: Vec<String> = pr_shas
        .iter()
        .take(4)
        .map(|(i, sha)| format!("{sha}:refs/merge-requests/{i}/head"))
        .collect();
    let mut gl_push_args = vec!["push", "gl"];
    gl_push_args.extend(gl_refspecs.iter().map(String::as_str));
    git(&seed, &gl_push_args);

    // Prepare local repo pointing at both remotes.
    git(&local, &["init", "--initial-branch=main", "."]);
    git(
        &local,
        &["remote", "add", "origin", bare_gh.to_str().expect("utf8")],
    );
    git(
        &local,
        &["remote", "add", "gitlab", bare_gl.to_str().expect("utf8")],
    );
    git(&local, &["fetch", "origin", "main"]);
    git(&local, &["checkout", "-b", "main", "FETCH_HEAD"]);

    // Snapshot FETCH_HEAD and refs/remotes/* before batch PR mirror sync.
    let fetch_head_path = local.join(".git").join("FETCH_HEAD");
    let fetch_head_before = std::fs::read_to_string(&fetch_head_path).unwrap();
    let remotes_before = git(&local, &["for-each-ref", "refs/remotes/"]);

    // Graph baseline under RefScope::Named before sync.
    let repo_str = local.to_str().expect("utf8");
    let before_graph = solve(repo_str, RefScope::Named);

    // Sync 55 GitHub PR refs in one bounded fetch.
    let gh_report = sync_pr_refs(repo_str, Some("origin"), Some(ForgeKind::GitHub)).unwrap();
    assert_eq!(gh_report.remote, "origin");
    assert_eq!(gh_report.forge_kind, ForgeKind::GitHub);
    assert_eq!(gh_report.ref_prefix, "refs/waylode/pr/origin/");
    assert_eq!(
        gh_report.refspec,
        "+refs/pull/*/head:refs/waylode/pr/origin/*"
    );
    assert_eq!(gh_report.mirrored_ref_count, 55);
    assert!(!gh_report.fetch_head_modified);
    assert!(!gh_report.remote_tracking_modified);

    // Sync 4 GitLab MR refs in one bounded fetch.
    let gl_report = sync_pr_refs(repo_str, Some("gitlab"), Some(ForgeKind::GitLab)).unwrap();
    assert_eq!(gl_report.remote, "gitlab");
    assert_eq!(gl_report.forge_kind, ForgeKind::GitLab);
    assert_eq!(gl_report.ref_prefix, "refs/waylode/pr/gitlab/");
    assert_eq!(
        gl_report.refspec,
        "+refs/merge-requests/*/head:refs/waylode/pr/gitlab/*"
    );
    assert_eq!(gl_report.mirrored_ref_count, 4);

    // FETCH_HEAD and refs/remotes/* must be untouched.
    let fetch_head_after = std::fs::read_to_string(&fetch_head_path).unwrap();
    let remotes_after = git(&local, &["for-each-ref", "refs/remotes/"]);
    assert_eq!(fetch_head_after, fetch_head_before);
    assert_eq!(remotes_after, remotes_before);

    // RefScope::Named commit graph must remain identical (zero unlabeled lanes).
    let after_graph = solve(repo_str, RefScope::Named);
    assert_eq!(after_graph.rows.len(), before_graph.rows.len());
    assert_eq!(after_graph.refs.len(), before_graph.refs.len());
    let before_lanes: Vec<u32> = before_graph.rows.iter().map(|r| r.lane).collect();
    let after_lanes: Vec<u32> = after_graph.rows.iter().map(|r| r.lane).collect();
    assert_eq!(after_lanes, before_lanes);

    // probe_hidden_history must NOT emit false warnings for refs/waylode/pr/*.
    let hidden = probe_hidden_history(repo_str).unwrap();
    assert_eq!(hidden.commits, 0);
    assert!(hidden.namespaces.is_empty());
    assert!(hidden_ref_warning(&hidden).is_none());

    // A non-PR custom namespace (e.g. refs/cmux/x) must STILL be detected,
    // without falsely attributing refs/waylode.
    let pr1_oid = git(&local, &["rev-parse", "refs/waylode/pr/origin/1"]);
    git(&local, &["update-ref", "refs/cmux/turn-1", &pr1_oid]);
    let hidden_with_cmux = probe_hidden_history(repo_str).unwrap();
    assert!(hidden_with_cmux.commits > 0);
    assert!(hidden_with_cmux.namespaces.contains_key("refs/cmux"));
    assert!(!hidden_with_cmux.namespaces.contains_key("refs/waylode"));
}

#[test]
fn offline_clustering_reuses_sqlite_wal_cache_without_respawning_git_diff_and_redacts_paths() {
    let scratch = tempfile::tempdir().expect("tempdir");
    let repo = scratch.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--initial-branch=main", "."]);

    std::fs::write(
        repo.join("secret_module_path.rs"),
        "pub fn v() -> i32 { 1 }\n",
    )
    .unwrap();
    std::fs::write(repo.join("other.rs"), "pub fn o() -> i32 { 0 }\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-m", "base"]);
    let base_sha = git(&repo, &["rev-parse", "HEAD"]);

    // PR #10 and PR #20: identical diff hunks, different author, email, date, and commit message.
    git(&repo, &["checkout", "-b", "pr10", &base_sha]);
    std::fs::write(
        repo.join("secret_module_path.rs"),
        "pub fn v() -> i32 { 42 }\n",
    )
    .unwrap();
    git(&repo, &["add", "secret_module_path.rs"]);
    git_env(
        &repo,
        &["commit", "-m", "PR 10: return 42"],
        &[
            ("GIT_AUTHOR_NAME", "Author One"),
            ("GIT_AUTHOR_EMAIL", "one@example.com"),
            ("GIT_AUTHOR_DATE", "2026-02-01T10:00:00Z"),
            ("GIT_COMMITTER_DATE", "2026-02-01T10:00:00Z"),
        ],
    );
    let pr10_sha = git(&repo, &["rev-parse", "HEAD"]);

    git(&repo, &["checkout", "-b", "pr20", &base_sha]);
    std::fs::write(
        repo.join("secret_module_path.rs"),
        "pub fn v() -> i32 { 42 }\n",
    )
    .unwrap();
    git(&repo, &["add", "secret_module_path.rs"]);
    git_env(
        &repo,
        &[
            "commit",
            "-m",
            "PR 20: exact duplicate with different metadata",
        ],
        &[
            ("GIT_AUTHOR_NAME", "Author Two"),
            ("GIT_AUTHOR_EMAIL", "two@example.com"),
            ("GIT_AUTHOR_DATE", "2026-03-15T22:30:00Z"),
            ("GIT_COMMITTER_DATE", "2026-03-15T22:30:00Z"),
        ],
    );
    let pr20_sha = git(&repo, &["rev-parse", "HEAD"]);

    // PR #30: near-duplicate of PR #10 (same first commit patch + extra commit on other.rs).
    git(&repo, &["checkout", "-b", "pr30", &pr10_sha]);
    std::fs::write(repo.join("other.rs"), "pub fn o() -> i32 { 99 }\n").unwrap();
    git(&repo, &["add", "other.rs"]);
    git(&repo, &["commit", "-m", "PR 30: extra commit"]);
    let pr30_sha = git(&repo, &["rev-parse", "HEAD"]);

    // Return to main and delete temporary branches so only refs/waylode/pr/origin/* hold the PRs.
    git(&repo, &["checkout", "main"]);
    git(&repo, &["branch", "-D", "pr10", "pr20", "pr30"]);
    git(
        &repo,
        &["update-ref", "refs/waylode/pr/origin/10", &pr10_sha],
    );
    git(
        &repo,
        &["update-ref", "refs/waylode/pr/origin/20", &pr20_sha],
    );
    git(
        &repo,
        &["update-ref", "refs/waylode/pr/origin/30", &pr30_sha],
    );

    let repo_str = repo.to_str().expect("utf8");
    let db_path = scratch.path().join("cache").join(PR_PATCH_INDEX_FILE_NAME);

    // First run populates SQLite WAL cache.
    let first = cluster_mirrored_prs_with_store_path(
        repo_str,
        Some("origin"),
        Some("main"),
        true,
        &db_path,
    )
    .unwrap();
    assert!(first.dry_run);
    assert!(first.requires_human_approval);
    assert!(!first.remote_writes_performed);
    assert_eq!(
        first.freshness.storage_backend,
        PrIndexStorageBackend::SqliteWal
    );
    assert_eq!(first.freshness.total_mirrored_prs, 3);
    assert_eq!(first.freshness.indexed_prs, 3);
    assert_eq!(first.freshness.cache_hits, 0);
    assert_eq!(first.freshness.cache_misses, 3);

    assert_eq!(first.exact_clusters.len(), 1);
    assert_eq!(first.exact_clusters[0].canonical_pr_number, 10);
    let exact_prs: Vec<u64> = first.exact_clusters[0]
        .members
        .iter()
        .map(|m| m.pr_number)
        .collect();
    assert_eq!(exact_prs, vec![10, 20]);

    assert_eq!(first.near_clusters.len(), 1);
    let near_prs: Vec<u64> = first.near_clusters[0]
        .members
        .iter()
        .map(|m| m.pr_number)
        .collect();
    assert_eq!(near_prs, vec![10, 20, 30]);
    assert!(first.near_clusters[0].shared_commit_patch_id_count >= 1);

    assert!(first
        .planned_actions
        .iter()
        .all(|a| a.approval_required && !a.executed));
    assert!(first.planned_actions.iter().any(|a| {
        a.cluster_kind == PrClusterKind::Exact
            && a.keep_pr_number == 10
            && a.candidate_close_pr_number == 20
    }));

    // Verify SQLite file never stores raw file paths or source code diff content.
    let raw_db_bytes = std::fs::read(&db_path).expect("sqlite file exists");
    let raw_db_text = String::from_utf8_lossy(&raw_db_bytes);
    assert!(
        !raw_db_text.contains("secret_module_path.rs"),
        "SQLite cache must never store raw file paths"
    );
    assert!(
        !raw_db_text.contains("pub fn v()"),
        "SQLite cache must never store source code diffs"
    );

    // Second run with no ref changes must reuse SQLite WAL cache with ZERO cache misses
    // (refresh_index=false proves it completes purely from pr_patch_index.v1.sqlite
    // without spawning git diff or git patch-id).
    let second = cluster_mirrored_prs_with_store_path(
        repo_str,
        Some("origin"),
        Some("main"),
        false,
        &db_path,
    )
    .unwrap();
    assert_eq!(
        second.freshness.storage_backend,
        PrIndexStorageBackend::SqliteWal
    );
    assert_eq!(second.freshness.cache_hits, 3);
    assert_eq!(second.freshness.cache_misses, 0);
    assert_eq!(second.freshness.stale_prs, 0);
    assert_eq!(second.exact_clusters, first.exact_clusters);
    assert_eq!(second.near_clusters, first.near_clusters);

    // Graceful in-memory fallback when SQLite path cannot be opened (directory path).
    let unwritable_path = scratch.path().join("is-a-directory");
    std::fs::create_dir_all(&unwritable_path).unwrap();
    let fallback = cluster_mirrored_prs_with_store_path(
        repo_str,
        Some("origin"),
        Some("main"),
        true,
        &unwritable_path,
    )
    .unwrap();
    assert_eq!(
        fallback.freshness.storage_backend,
        PrIndexStorageBackend::Memory
    );
    assert_eq!(fallback.exact_clusters, first.exact_clusters);

    // Read-only MCP tool returns deterministic dry-run report with zero remote writes.
    let mut era = Era::Modern;
    let req = JsonRpcRequest {
        jsonrpc: "2.0".to_string(),
        id: Some(json!(1)),
        method: "tools/call".to_string(),
        params: json!({
            "_meta": {
                "io.modelcontextprotocol/protocolVersion": waylode_lib::mcp::PROTOCOL_VERSION,
                "io.modelcontextprotocol/clientCapabilities": {}
            },
            "name": "waylode_pr_clusters",
            "arguments": {
                "repo_path": repo_str,
                "remote": "origin",
                "base_ref": "main"
            }
        }),
    };
    let resp = process_request(req, &mut era).expect("MCP JSON-RPC response");
    assert!(resp.error.is_none(), "MCP error: {:?}", resp.error);
    let result = resp.result.expect("MCP result");
    assert_ne!(result["isError"], true, "MCP tool error: {result}");
    let structured = &result["structuredContent"];
    assert_eq!(structured["dry_run"], true);
    assert_eq!(structured["requires_human_approval"], true);
    assert_eq!(structured["remote_writes_performed"], false);
    assert_eq!(structured["exact_clusters"].as_array().unwrap().len(), 1);
}

#[test]
fn ref_cache_stamping_does_not_degrade_when_mirrored_prs_exceed_max_stamp_entries() {
    let scratch = tempfile::tempdir().expect("tempdir");
    let repo = scratch.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    git(&repo, &["init", "--initial-branch=main", "."]);
    std::fs::write(repo.join("a.txt"), "hello\n").unwrap();
    git(&repo, &["add", "a.txt"]);
    git(&repo, &["commit", "-m", "init"]);
    let head_sha = git(&repo, &["rev-parse", "HEAD"]);

    // Create 4,200 loose mirrored PR refs (> MAX_STAMP_ENTRIES = 4096) under refs/waylode/pr/origin/.
    let pr_dir = repo
        .join(".git")
        .join("refs")
        .join("waylode")
        .join("pr")
        .join("origin");
    std::fs::create_dir_all(&pr_dir).unwrap();
    let payload = format!("{head_sha}\n");
    for i in 1..=4200usize {
        std::fs::write(pr_dir.join(i.to_string()), &payload).unwrap();
    }

    let repo_str = repo.to_str().expect("utf8");
    // Normal branch decoration listing under RefScope::Named must remain intact.
    let listing = list_ref_decorations(repo_str, RefScope::Named).unwrap();
    assert!(listing.decorations.iter().any(|d| d.name == "main"));
    assert!(listing
        .decorations
        .iter()
        .all(|d| !d.name.starts_with("refs/waylode/pr/")));

    // probe_hidden_history must still succeed with zero warnings and skip refs/waylode/pr in stamping.
    let hidden = probe_hidden_history(repo_str).unwrap();
    assert_eq!(hidden.commits, 0);
    assert!(hidden_ref_warning(&hidden).is_none());
}
