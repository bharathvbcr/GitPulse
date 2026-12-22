// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

/// The test home, set up before `main`: this crate links the library without
/// its test-only stores, so without it a test writes to the real profile.
#[path = "../../../src-tauri/src/test_support/env.rs"]
mod hermetic_env;

use std::path::Path;
use std::process::Command;
use waylode_lib::engine::agent_bus::{OdbPairConflict, ParallelAgentRadarReport};
use waylode_lib::github::pr_preflight::preflight_pull_request;
use waylode_lib::github::{
    build_radar_check_request, publish_radar_pr_check_with_transport, GitHubRepoRef,
    RadarCheckOptions, RadarCheckTarget,
};
use waylode_lib::ipc_error::CommandError;

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// The resolver epoch a current code map is stamped with, from the manifest the
/// app embeds. This crate does not link `devmap-resolve`, and a number written
/// here goes stale on the next re-vendor, which makes the map read as stale too.
fn current_resolver_epoch() -> String {
    let manifest: serde_json::Value =
        serde_json::from_str(waylode_lib::tool_install::compat::EMBEDDED_MANIFEST_JSON)
            .expect("the embedded schema manifest parses");
    manifest["devmap_formats"]["resolution_reuse_epoch"]
        .as_str()
        .expect("the embedded schema manifest names the resolver epoch")
        .to_owned()
}

fn commit_file(dir: &Path, rel: &str, content: &str, msg: &str) -> String {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(&path, content).unwrap();
    run_git(dir, &["add", rel]);
    run_git(dir, &["commit", "-q", "-m", msg]);
    run_git(dir, &["rev-parse", "HEAD"])
}

#[test]
fn cli_binary_radar_runs_on_inert_unapproved_repo_and_exits_10_on_peer_ref_conflict() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("ci-inert");
    std::fs::create_dir_all(&repo).unwrap();

    run_git(&repo, &["init", "-q", "-b", "main"]);
    run_git(&repo, &["config", "user.name", "Waylode CI"]);
    run_git(&repo, &["config", "user.email", "ci@waylode.local"]);
    commit_file(&repo, "shared.rs", "fn a() { 1 }\n", "base");

    // Seed conflicting peer PR #201 ref
    run_git(&repo, &["checkout", "-q", "-b", "pr-201"]);
    commit_file(&repo, "shared.rs", "fn a() { 201 }\n", "pr 201");
    run_git(&repo, &["update-ref", "refs/waylode/pr/201/head", "HEAD"]);

    // Seed clean peer PR #202 ref
    run_git(&repo, &["checkout", "-q", "main"]);
    run_git(&repo, &["checkout", "-q", "-b", "pr-202"]);
    commit_file(&repo, "other.rs", "fn b() {}\n", "pr 202");
    run_git(&repo, &["update-ref", "refs/waylode/pr/202/head", "HEAD"]);

    // Checkout PR under test in detached HEAD (single worktree, unapproved inert repo)
    run_git(&repo, &["checkout", "-q", "main"]);
    run_git(&repo, &["checkout", "-q", "-b", "feat/pr-203"]);
    commit_file(&repo, "shared.rs", "fn a() { 203 }\n", "pr 203");
    run_git(&repo, &["checkout", "-q", "--detach", "HEAD"]);

    let bin = env!("CARGO_BIN_EXE_waylode-worktree");

    // Clean peer ref -> exit 0
    let clean = Command::new(bin)
        .args([
            "--json",
            "radar",
            "--repo",
            repo.to_str().unwrap(),
            "--branch",
            "feat/pr-203",
            "--peer-ref",
            "refs/waylode/pr/202/head",
            "--fail-on",
            "odb",
        ])
        .output()
        .expect("run waylode-worktree radar");
    assert_eq!(
        clean.status.code(),
        Some(0),
        "expected exit 0 on clean peer ref, stderr={}",
        String::from_utf8_lossy(&clean.stderr)
    );

    // Conflicting peer ref -> exit 10
    let conflict = Command::new(bin)
        .args([
            "--json",
            "radar",
            "--repo",
            repo.to_str().unwrap(),
            "--branch",
            "feat/pr-203",
            "--peer-ref",
            "refs/waylode/pr/201/head",
            "--fail-on",
            "odb",
        ])
        .output()
        .expect("run waylode-worktree radar conflict");
    assert_eq!(
        conflict.status.code(),
        Some(10),
        "expected exit 10 on conflicting peer ref, stdout={}, stderr={}",
        String::from_utf8_lossy(&conflict.stdout),
        String::from_utf8_lossy(&conflict.stderr)
    );
    let parsed: serde_json::Value =
        serde_json::from_slice(&conflict.stdout).expect("valid radar JSON");
    assert_eq!(parsed["ok"], serde_json::json!(false));
    assert_eq!(parsed["collision"], serde_json::json!(true));
    assert_eq!(parsed["failed_layers"], serde_json::json!(["odb"]));
}

#[test]
fn stale_peer_pr_conflicts_with_synthetic_merge_but_passes_on_detached_pr_head() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("ci-synthetic-merge");
    std::fs::create_dir_all(&repo).unwrap();

    run_git(&repo, &["init", "-q", "-b", "main"]);
    run_git(&repo, &["config", "user.name", "Waylode CI"]);
    run_git(&repo, &["config", "user.email", "ci@waylode.local"]);
    let old_main = commit_file(&repo, "shared.txt", "base\n", "initial main");
    commit_file(&repo, "unrelated.txt", "orig\n", "add unrelated file");
    let base_sha = run_git(&repo, &["rev-parse", "HEAD"]);
    assert_ne!(old_main, base_sha);

    // Stale open peer PR #301 branched from base_sha and editing shared.txt.
    run_git(&repo, &["checkout", "-q", "-b", "pr-301", &base_sha]);
    commit_file(&repo, "shared.txt", "peer pr 301 edit\n", "pr 301");
    run_git(&repo, &["update-ref", "refs/waylode/pr/301/head", "HEAD"]);

    // Advance main with a conflicting edit to shared.txt (so PR #301 is now stale).
    run_git(&repo, &["checkout", "-q", "main"]);
    commit_file(&repo, "shared.txt", "advanced main edit\n", "advance main");

    // Active PR #302 branched from base_sha and only editing unrelated.txt.
    run_git(&repo, &["checkout", "-q", "-b", "feat/pr-302", &base_sha]);
    let pr_302_head = commit_file(&repo, "unrelated.txt", "pr 302 unrelated edit\n", "pr 302");

    // Build a synthetic merge commit (analogous to GitHub's refs/pull/302/merge)
    // combining advanced main with PR #302.
    run_git(&repo, &["checkout", "-q", "-b", "synthetic-merge", "main"]);
    run_git(
        &repo,
        &[
            "merge",
            "-q",
            "--no-ff",
            "feat/pr-302",
            "-m",
            "synthetic refs/pull/302/merge",
        ],
    );
    let synthetic_merge_sha = run_git(&repo, &["rev-parse", "HEAD"]);

    let bin = env!("CARGO_BIN_EXE_waylode-worktree");

    // 1. Checking out the synthetic merge commit in detached HEAD triggers a
    //    false-positive ODB collision on shared.txt against stale peer PR #301.
    run_git(&repo, &["checkout", "-q", "--detach", &synthetic_merge_sha]);
    let merge_scan = Command::new(bin)
        .args([
            "--json",
            "radar",
            "--repo",
            repo.to_str().unwrap(),
            "--branch",
            "feat/pr-302",
            "--peer-ref",
            "refs/waylode/pr/301/head",
            "--fail-on",
            "odb",
        ])
        .output()
        .expect("run radar on synthetic merge commit");
    assert_eq!(
        merge_scan.status.code(),
        Some(10),
        "expected false-positive exit 10 on synthetic merge commit, stdout={}, stderr={}",
        String::from_utf8_lossy(&merge_scan.stdout),
        String::from_utf8_lossy(&merge_scan.stderr)
    );
    let merge_parsed: serde_json::Value =
        serde_json::from_slice(&merge_scan.stdout).expect("valid radar JSON");
    assert_eq!(merge_parsed["ok"], serde_json::json!(false));
    assert_eq!(merge_parsed["collision"], serde_json::json!(true));
    assert_eq!(merge_parsed["failed_layers"], serde_json::json!(["odb"]));

    // 2. Checking out PR #302's actual head commit in detached HEAD compares PR
    //    head trees directly and passes cleanly with exit 0.
    run_git(&repo, &["checkout", "-q", "--detach", &pr_302_head]);
    let head_scan = Command::new(bin)
        .args([
            "--json",
            "radar",
            "--repo",
            repo.to_str().unwrap(),
            "--branch",
            "feat/pr-302",
            "--peer-ref",
            "refs/waylode/pr/301/head",
            "--fail-on",
            "odb",
        ])
        .output()
        .expect("run radar on detached PR head");
    assert_eq!(
        head_scan.status.code(),
        Some(0),
        "expected exit 0 on detached PR head, stdout={}, stderr={}",
        String::from_utf8_lossy(&head_scan.stdout),
        String::from_utf8_lossy(&head_scan.stderr)
    );
    let head_parsed: serde_json::Value =
        serde_json::from_slice(&head_scan.stdout).expect("valid radar JSON");
    assert_eq!(head_parsed["ok"], serde_json::json!(true));
    assert_eq!(
        head_parsed["radar"]["odb_merge_conflicts"],
        serde_json::json!([])
    );
}

#[test]
fn publisher_builds_check_run_and_falls_back_to_commit_status() {
    let remote = GitHubRepoRef {
        host: "github.com".to_string(),
        owner: "bharathvbcr".to_string(),
        name: "GitPulse".to_string(),
    };
    let sha = "0123456789abcdef0123456789abcdef01234567";
    let report = ParallelAgentRadarReport {
        worktrees_scanned: 1,
        worktrees_unscanned: 0,
        lanes_registered: 0,
        csr_graph_available: false,
        csr_generation: None,
        claim_conflicts: Vec::new(),
        semantic_conflicts: Vec::new(),
        odb_merge_conflicts: vec![OdbPairConflict {
            worktree_a: "/tmp/ci".into(),
            branch_a: Some("feat/pr-1".into()),
            worktree_b: "peer-ref:refs/waylode/pr/2/head".into(),
            branch_b: Some("refs/waylode/pr/2/head".into()),
            state: "conflict".into(),
            paths: vec!["src/lib.rs".into()],
            paths_total: 1,
            reason: None,
        }],
        truncated: false,
        scan_errors: Vec::new(),
    };
    let opts = RadarCheckOptions::default();

    let cr_req =
        build_radar_check_request(&remote, sha, &report, RadarCheckTarget::CheckRun, &opts)
            .expect("build check run request");
    assert_eq!(cr_req.endpoint, "repos/bharathvbcr/GitPulse/check-runs");
    assert_eq!(cr_req.payload["conclusion"], "failure");

    let mut endpoints = Vec::new();
    let outcome = publish_radar_pr_check_with_transport(&remote, sha, &report, &opts, |req| {
        endpoints.push(req.endpoint.clone());
        if req.endpoint.ends_with("/check-runs") {
            Err(CommandError::plain("403 forbidden on fork PR"))
        } else {
            Ok(serde_json::json!({ "state": "failure", "context": "waylode/collision-radar" }))
        }
    })
    .expect("fallback should succeed");

    assert_eq!(
        endpoints,
        vec![
            "repos/bharathvbcr/GitPulse/check-runs".to_string(),
            format!("repos/bharathvbcr/GitPulse/statuses/{sha}"),
        ]
    );
    assert_eq!(outcome.target, RadarCheckTarget::CommitStatus);
}

#[test]
fn preflight_report_surfaces_collision_radar_and_devmap_blast_and_degrades_gracefully() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();

    run_git(root, &["init", "-q", "-b", "main"]);
    run_git(root, &["config", "user.name", "Waylode Test"]);
    run_git(root, &["config", "user.email", "test@waylode.local"]);
    commit_file(root, "src/callee.rs", "pub fn probe_callee() {}\n", "base");

    // Create feature branch modifying src/callee.rs
    run_git(root, &["checkout", "-q", "-b", "feat/a"]);
    commit_file(
        root,
        "src/callee.rs",
        "pub fn probe_callee() { /* feat a */ }\n",
        "feat a",
    );

    // 1. Without DevMap store and without sibling worktrees: radar clean, DevMap degrades gracefully.
    let clean_report =
        preflight_pull_request(root.to_str().unwrap(), None, Some("main")).expect("preflight");
    assert_eq!(clean_report.collision_radar.state, "clean");
    assert_eq!(clean_report.collision_radar.odb_conflicts, 0);
    assert!(!clean_report.devmap_blast.available);
    assert_eq!(clean_report.devmap_blast.changed_files_count, 1);

    // 2. Add conflicting sibling worktree -> Collision Radar surfaces ODB conflict and blocks preflight.
    let peer_dir = tempfile::tempdir().unwrap();
    let peer_wt = peer_dir.path().join("wt-b");
    run_git(
        root,
        &[
            "worktree",
            "add",
            "-b",
            "feat/b",
            peer_wt.to_str().unwrap(),
            "main",
        ],
    );
    commit_file(
        &peer_wt,
        "src/callee.rs",
        "pub fn probe_callee() { /* feat b */ }\n",
        "feat b",
    );

    let conflict_report =
        preflight_pull_request(root.to_str().unwrap(), None, Some("main")).expect("preflight");
    assert_eq!(conflict_report.verdict, "blocked");
    assert_eq!(conflict_report.collision_radar.state, "conflict");
    assert!(conflict_report.collision_radar.odb_conflicts >= 1);
    assert!(conflict_report
        .collision_radar
        .conflict_paths
        .iter()
        .any(|p| p == "src/callee.rs"));

    // 3. Populate a fresh DevMap SQLite store -> DevMap blast radius is surfaced.
    let canon_root = std::fs::canonicalize(root).unwrap();
    commit_file(
        root,
        "tests/callee_test.rs",
        "#[test]\nfn test_callee() { probe_callee(); }\n",
        "add test file",
    );
    let head_sha = run_git(root, &["rev-parse", "HEAD"]);
    let scanned = devmap_extract::scan_tree(&canon_root).unwrap();
    let hashes: std::collections::BTreeMap<String, u64> = scanned
        .file_hashes()
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity("rust");

    let store_path = devmap_query::paths::store_path(&canon_root);
    if let Some(parent) = store_path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let store = devmap_store::Store::open(&store_path).expect("open devmap store");
    store.bind_repo_root(&canon_root).unwrap();
    drop(store);

    let conn = rusqlite::Connection::open(&store_path).expect("open sqlite");
    let files = ["tests/callee_test.rs", "src/callee.rs"];
    for (id, path) in (1i64..).zip(files) {
        conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, path))
            .unwrap();
    }
    let analysis = serde_json::json!({
        "resolver_epoch": current_resolver_epoch(),
        "total_files": 2,
        "total_symbols": 2,
        "total_edges": 1,
        "dead_symbols": [],
        "communities": [],
        "status": "Ok",
        "unresolved_calls": 0,
    })
    .to_string();
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 0.0, ?1, ?2, ?3)",
        (&head_sha, &analysis, canon_root.to_string_lossy().as_ref()),
    )
    .unwrap();
    for (id, path) in (1i64..).zip(files) {
        let hash = hashes.get(path).copied().unwrap_or(id as u64) as i64;
        conn.execute(
            "INSERT INTO file_payloads
               (payload_id, file_id, content_hash, language,
                parse_outcome_json, engine_json, extraction_json,
                entry_wiring_json, grammar_version, analyzer_version)
             VALUES (?1, ?1, ?2, 'rust', '\"Clean\"', '\"ConfigScanner\"', '{}', '[]', ?3, ?4)",
            (id, hash, &grammar_ver, &analyzer_ver),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to) VALUES (?1, ?1, 1, NULL)",
            [id],
        )
        .unwrap();
    }
    for (file_id, name) in [(1i64, "test_callee"), (2, "probe_callee")] {
        conn.execute(
            "INSERT INTO payload_nodes
               (payload_id, ord_in_file, name, qualified_name, kind, span_start, span_end, is_exported)
             VALUES (?1, 0, ?2, ?2, 'Function', 0, 20, 1)",
            (file_id, name),
        )
        .unwrap();
        let fts_rowid = file_id << 24;
        conn.execute(
            "INSERT INTO nodes_fts (rowid, name, qualified_name, path) VALUES (?1, ?2, ?2, ?3)",
            (fts_rowid, name, files[(file_id - 1) as usize]),
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO edge_rows
           (edge_id, source_file_id, target_file_id, source_symbol, target_symbol, edge_kind, confidence, valid_from, valid_to)
         VALUES (0, 1, 2, 'test_callee', 'probe_callee', 'Calls', 0.9, 1, NULL)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO build_history
           (generation_id, built_at, head_sha, files, symbols, edges,
            dead_confident, dead_ambiguous, parse_failed, languages_covered,
            build_ms, db_bytes)
         VALUES (1, 0.0, ?1, 2, 2, 1, 0, 0, 0, 1, NULL, 0)",
        [&head_sha],
    )
    .unwrap();
    drop(conn);

    let blast_report = preflight_pull_request(canon_root.to_str().unwrap(), None, Some("main"))
        .expect("preflight");
    assert!(
        blast_report.devmap_blast.available,
        "expected devmap_blast available: {:?}",
        blast_report.devmap_blast
    );
    assert_eq!(blast_report.devmap_blast.changed_files_count, 2);
    assert!(
        blast_report.devmap_blast.total_impacted >= 1,
        "expected total_impacted >= 1: {:?}",
        blast_report.devmap_blast
    );
    assert!(
        blast_report.devmap_blast.affected_tests_count >= 1,
        "expected affected_tests_count >= 1: {:?}",
        blast_report.devmap_blast
    );
}
