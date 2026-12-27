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

/// The command line keeps a log file. What a test starts keeps it in the test's own home,
/// not in the log folder of whoever runs the tests.
#[test]
fn the_log_of_a_started_command_line_stays_in_the_tests_home() {
    fn logs_under(dir: &Path) -> usize {
        let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
        entries
            .map(|entry| match entry.file_type() {
                Ok(kind) if kind.is_dir() => logs_under(&entry.path()),
                Ok(_) => usize::from(entry.file_name() == "waylode-worktree.log"),
                Err(_) => 0,
            })
            .sum()
    }
    let dir = tempfile::tempdir().unwrap();
    Command::new(env!("CARGO_BIN_EXE_waylode-worktree"))
        .args(["--json", "radar", "--repo"])
        .arg(dir.path())
        .output()
        .expect("run waylode-worktree radar");
    assert_eq!(logs_under(&hermetic_env::hermetic::root()), 1);
}

/// A CI checkout nobody approved, in detached HEAD.
#[test]
fn cli_binary_radar_runs_on_inert_unapproved_repo() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("ci-inert");
    std::fs::create_dir_all(&repo).unwrap();
    run_git(&repo, &["init", "-q", "-b", "main"]);
    run_git(&repo, &["config", "user.name", "Waylode CI"]);
    run_git(&repo, &["config", "user.email", "ci@waylode.local"]);
    commit_file(&repo, "shared.rs", "fn a() { 1 }\n", "base");
    run_git(&repo, &["checkout", "-q", "--detach", "HEAD"]);

    let clean = Command::new(env!("CARGO_BIN_EXE_waylode-worktree"))
        .args(["--json", "radar", "--repo"])
        .arg(&repo)
        .args(["--branch", "feat/pr-203", "--fail-on", "odb"])
        .output()
        .expect("run waylode-worktree radar");
    assert_eq!(
        clean.status.code(),
        Some(0),
        "stderr={}",
        String::from_utf8_lossy(&clean.stderr)
    );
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

    // Nobody has approved this repository: refused, with no verdict.
    let unapproved = Command::new(bin)
        .args(["--json", "radar", "--repo"])
        .arg(&repo)
        .args(["--peer-ref", "refs/waylode/pr/201/head"])
        .output()
        .expect("run waylode-worktree radar unapproved");
    assert_eq!(
        unapproved.status.code(),
        Some(1),
        "stdout={}",
        String::from_utf8_lossy(&unapproved.stdout)
    );
    let _trust = SessionTrustGuard::stored(&repo);
    let before = repository_state(&repo);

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
    assert_eq!(repository_state(&repo), before);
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
    let _trust = SessionTrustGuard::stored(&repo);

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
        semantic_unchecked: None,
        gate_verdict: None,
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
    conn.execute_batch(include_str!(
        "../../../src-tauri/tests/fixtures/devmap_edge_rows.sql"
    ))
    .unwrap();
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

struct SessionTrustGuard(String);

impl SessionTrustGuard {
    fn grant(repo: &Path) -> Self {
        let repo_str = repo.to_string_lossy().into_owned();
        let view = waylode_lib::repository_trust::inspect(&repo_str).expect("inspect trust");
        waylode_lib::repository_trust::grant(&repo_str, &view.identity, false)
            .expect("grant session trust");
        Self(repo_str)
    }
}

impl SessionTrustGuard {
    /// An approval the CLI, run as a child process, sees: stored in this test's
    /// own home.
    fn stored(repo: &Path) -> Self {
        let repo_str = repo.to_string_lossy().into_owned();
        let view = waylode_lib::repository_trust::inspect(&repo_str).expect("inspect trust");
        waylode_lib::repository_trust::grant(&repo_str, &view.identity, true)
            .expect("grant stored trust");
        Self(repo_str)
    }
}

/// Everything a comparison must leave as it was: the checkouts, the refs and the
/// objects.
fn repository_state(repo: &Path) -> [String; 3] {
    [
        run_git(repo, &["worktree", "list", "--porcelain"]),
        run_git(repo, &["for-each-ref"]),
        run_git(repo, &["count-objects", "-v"]),
    ]
}

impl Drop for SessionTrustGuard {
    fn drop(&mut self) {
        let _ = waylode_lib::repository_trust::revoke(&self.0);
    }
}

#[test]
fn file_scoped_disjoint_claims_pass_claim_cli_and_preflight_while_unscoped_second_file_blocks() {
    use std::collections::BTreeMap;
    use waylode_lib::engine::agent_bus::{
        evaluate_launch_preflight, register_or_update_lane_with_file_symbols, AgentLaneClaim,
        LaunchPreflightRequest,
    };

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    std::fs::create_dir_all(&root).unwrap();
    run_git(&root, &["init", "-q", "-b", "main"]);
    run_git(&root, &["config", "user.name", "Waylode Test"]);
    run_git(&root, &["config", "user.email", "test@waylode.local"]);
    commit_file(
        &root,
        "src/a.rs",
        "pub fn alpha() {}\npub fn beta() {}\n",
        "init a",
    );
    commit_file(&root, "src/b.rs", "pub fn shared_b() {}\n", "init b");
    let _trust = SessionTrustGuard::grant(&root);

    let repo_str = root.to_string_lossy().into_owned();

    // Agent 1 claims symbols ["alpha"] in src/a.rs AND all of src/b.rs (unscoped).
    let mut a1_file_syms = BTreeMap::new();
    a1_file_syms.insert("src/a.rs".to_string(), vec!["alpha".to_string()]);
    let (claim1, conflicts1) = register_or_update_lane_with_file_symbols(
        &repo_str,
        "agent-1",
        "feat/a1",
        Some(&repo_str),
        &[],
        &["src/a.rs".to_string(), "src/b.rs".to_string()],
        &[],
        &a1_file_syms,
    )
    .expect("register agent-1");
    assert!(conflicts1.is_empty(), "first lane has no conflicts");
    assert_eq!(
        claim1.file_symbols.get("src/a.rs"),
        Some(&vec!["alpha".to_string()])
    );
    assert!(!claim1.file_symbols.contains_key("src/b.rs"));

    // 1. Agent 2 claims disjoint symbol ["beta"] on src/a.rs ONLY -> passes claim conflict & preflight!
    let mut a2_file_syms = BTreeMap::new();
    a2_file_syms.insert("src/a.rs".to_string(), vec!["beta".to_string()]);
    let (_claim2, conflicts2) = register_or_update_lane_with_file_symbols(
        &repo_str,
        "agent-2",
        "feat/a2",
        Some(&repo_str),
        &[],
        &["src/a.rs".to_string()],
        &[],
        &a2_file_syms,
    )
    .expect("register agent-2");
    assert!(
        conflicts2.is_empty(),
        "disjoint file-scoped symbol claim on src/a.rs must pass: {conflicts2:?}"
    );

    let preflight_disjoint = evaluate_launch_preflight(&LaunchPreflightRequest {
        repo_path: repo_str.clone(),
        candidate_files: vec!["src/a.rs".to_string()],
        candidate_file_symbols: a2_file_syms.clone(),
        exclude_agent_id: Some("agent-2".to_string()),
        isolate_worktree: true,
        ..LaunchPreflightRequest::default()
    })
    .expect("preflight disjoint");
    assert!(
        !preflight_disjoint.blocked && preflight_disjoint.claim_hits.is_empty(),
        "preflight must allow disjoint file-scoped symbol claim on src/a.rs: {preflight_disjoint:?}"
    );

    // 2. Agent 2 now ALSO claims unscoped src/b.rs -> src/a.rs stays exempt, src/b.rs blocks!
    let (_claim2_both, conflicts2_both) = register_or_update_lane_with_file_symbols(
        &repo_str,
        "agent-2",
        "feat/a2",
        Some(&repo_str),
        &[],
        &["src/a.rs".to_string(), "src/b.rs".to_string()],
        &[],
        &a2_file_syms,
    )
    .expect("register agent-2 with b.rs");
    assert_eq!(conflicts2_both.len(), 1, "{conflicts2_both:?}");
    assert_eq!(conflicts2_both[0].overlapping_files, vec!["src/b.rs"]);

    let preflight_with_b = evaluate_launch_preflight(&LaunchPreflightRequest {
        repo_path: repo_str.clone(),
        candidate_files: vec!["src/a.rs".to_string(), "src/b.rs".to_string()],
        candidate_file_symbols: a2_file_syms,
        exclude_agent_id: Some("agent-2".to_string()),
        isolate_worktree: true,
        ..LaunchPreflightRequest::default()
    })
    .expect("preflight with b.rs");
    assert!(preflight_with_b.blocked, "{preflight_with_b:?}");
    assert_eq!(preflight_with_b.claim_hits.len(), 1);
    assert_eq!(
        preflight_with_b.claim_hits[0].overlapping_files,
        vec!["src/b.rs"]
    );

    // 3. Legacy claim record without `file_symbols` deserializes cleanly.
    let legacy_json = serde_json::json!({
        "agent_id": "legacy-agent",
        "branch": "feat/legacy",
        "worktree_path": null,
        "sparse_cone": [],
        "claimed_files": ["src/a.rs"],
        "claimed_symbols": ["alpha"],
        "updated_at_ms": 12345
    });
    let legacy_claim: AgentLaneClaim =
        serde_json::from_value(legacy_json).expect("legacy AgentLaneClaim deserialization");
    assert!(legacy_claim.file_symbols.is_empty());
    assert_eq!(legacy_claim.claimed_symbols, vec!["alpha"]);
}

#[test]
fn cli_radar_fail_on_odb_writes_gate_verdict_and_radar_publish_dry_run_succeeds_on_advisory_claims()
{
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();

    run_git(&repo, &["init", "-q", "-b", "main"]);
    run_git(&repo, &["config", "user.name", "Waylode CI"]);
    run_git(&repo, &["config", "user.email", "ci@waylode.local"]);
    let head_sha = commit_file(&repo, "shared.rs", "pub fn shared() {}\n", "base");
    let _trust = SessionTrustGuard::grant(&repo);

    // Register two conflicting lane claims on shared.rs so Layer 1 has a claim conflict,
    // while Layer 3 ODB is completely clean.
    waylode_lib::engine::agent_bus::register_or_update_lane(
        repo.to_str().unwrap(),
        "agent-a",
        "main",
        Some(repo.to_str().unwrap()),
        &[],
        &["shared.rs".to_string()],
        &[],
    )
    .expect("claim a");
    waylode_lib::engine::agent_bus::register_or_update_lane(
        repo.to_str().unwrap(),
        "agent-b",
        "feat/b",
        None,
        &[],
        &["shared.rs".to_string()],
        &[],
    )
    .expect("claim b");

    let bin = env!("CARGO_BIN_EXE_waylode-worktree");
    let radar_out = Command::new(bin)
        .args([
            "--json",
            "radar",
            "--repo",
            repo.to_str().unwrap(),
            "--fail-on",
            "odb",
        ])
        .output()
        .expect("run radar");
    assert_eq!(
        radar_out.status.code(),
        Some(0),
        "expected exit 0 when only advisory claim conflict exists under --fail-on odb, stdout={}, stderr={}",
        String::from_utf8_lossy(&radar_out.stdout),
        String::from_utf8_lossy(&radar_out.stderr)
    );
    let radar_json: serde_json::Value =
        serde_json::from_slice(&radar_out.stdout).expect("valid radar JSON");
    assert_eq!(
        radar_json["gate_verdict"]["decision"],
        serde_json::json!("pass")
    );
    assert_eq!(
        radar_json["gate_verdict"]["blocking_conflicts"],
        serde_json::json!(0)
    );
    assert_eq!(
        radar_json["gate_verdict"]["advisory_conflicts"],
        serde_json::json!(1)
    );
    assert_eq!(
        radar_json["radar"]["claim_conflicts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    let report_file = dir.path().join("radar-report.json");
    std::fs::write(&report_file, &radar_out.stdout).unwrap();

    let publish_out = Command::new(bin)
        .args([
            "--json",
            "radar-publish",
            "--report",
            report_file.to_str().unwrap(),
            "--repo-slug",
            "bharathvbcr/GitPulse",
            "--head-sha",
            &head_sha,
            "--dry-run",
        ])
        .output()
        .expect("run radar-publish --dry-run");
    assert_eq!(
        publish_out.status.code(),
        Some(0),
        "radar-publish --dry-run failed: {}",
        String::from_utf8_lossy(&publish_out.stderr)
    );
    let publish_json: serde_json::Value =
        serde_json::from_slice(&publish_out.stdout).expect("valid radar-publish JSON");
    assert_eq!(
        publish_json["check_run"]["payload"]["conclusion"],
        serde_json::json!("success")
    );
    assert_eq!(
        publish_json["commit_status"]["payload"]["state"],
        serde_json::json!("success")
    );
}

#[test]
fn single_checkout_peer_ref_scan_detects_semantic_conflict_and_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("ci-semantic-peer");
    std::fs::create_dir_all(&repo).unwrap();

    run_git(&repo, &["init", "-q", "-b", "main"]);
    run_git(&repo, &["config", "user.name", "Waylode CI"]);
    run_git(&repo, &["config", "user.email", "ci@waylode.local"]);
    commit_file(
        &repo,
        "src/callee.rs",
        "pub fn probe_callee() {}\n",
        "base callee",
    );
    let base_sha = commit_file(
        &repo,
        "src/caller.rs",
        "pub fn probe_caller() { probe_callee(); }\n",
        "base caller",
    );

    // Seed DevMap SQLite + CSR sidecar indexed at `base_sha` with edge:
    // probe_caller (src/caller.rs) --Calls--> probe_callee (src/callee.rs).
    let canon_root = std::fs::canonicalize(&repo).unwrap();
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
    let files = ["src/caller.rs", "src/callee.rs"];
    for (id, path) in (1i64..).zip(files) {
        conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, path))
            .unwrap();
    }
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 0.0, ?1, '{\"resolver_epoch\":\"36\",\"total_files\":2,\"total_symbols\":2,\"total_edges\":1,\"dead_symbols\":[],\"communities\":[],\"status\":\"Ok\",\"unresolved_calls\":0}', ?2)",
        (&base_sha, canon_root.to_string_lossy().as_ref()),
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
    for (file_id, name) in [(1i64, "probe_caller"), (2, "probe_callee")] {
        conn.execute(
            "INSERT INTO payload_nodes
               (payload_id, ord_in_file, name, qualified_name, kind, span_start, span_end, is_exported)
             VALUES (?1, 0, ?2, ?2, 'Function', 0, 42, 1)",
            (file_id, name),
        )
        .unwrap();
    }
    conn.execute_batch(include_str!(
        "../../../src-tauri/tests/fixtures/devmap_edge_rows.sql"
    ))
    .unwrap();
    conn.execute(
        "INSERT INTO edge_rows
           (edge_id, source_file_id, target_file_id, source_symbol, target_symbol, edge_kind, confidence, valid_from, valid_to)
         VALUES (0, 1, 2, 'probe_caller', 'probe_callee', 'Calls', 0.95, 1, NULL)",
        [],
    )
    .unwrap();
    drop(conn);

    let store = devmap_store::Store::open(&store_path).unwrap();
    let (_, edge_index) = store.generation_edges_with_id().unwrap().unwrap();
    let csr_path = devmap_store::Store::csr_sidecar_path(&store_path);
    edge_index.to_csr_writer().write_to_file(&csr_path).unwrap();
    drop(store);

    // Peer PR #401 edits src/callee.rs (disjoint file from PR #402, so ODB is clean,
    // but 1-hop semantically linked via CSR!).
    run_git(&repo, &["checkout", "-q", "-b", "pr-401", &base_sha]);
    commit_file(
        &repo,
        "src/callee.rs",
        "pub fn probe_callee() { /* peer pr 401 */ }\n",
        "pr 401 edit callee",
    );
    run_git(&repo, &["update-ref", "refs/waylode/pr/401/head", "HEAD"]);

    // Current PR #402 in single-checkout detached HEAD edits src/caller.rs.
    run_git(&repo, &["checkout", "-q", "-b", "feat/pr-402", &base_sha]);
    commit_file(
        &repo,
        "src/caller.rs",
        "pub fn probe_caller() { probe_callee(); /* pr 402 */ }\n",
        "pr 402 edit caller",
    );
    run_git(&repo, &["checkout", "-q", "--detach", "HEAD"]);

    let _trust = SessionTrustGuard::grant(&canon_root);

    let before = repository_state(&repo);
    // The scan detects 1-hop cross-PR semantic conflict with zero ODB conflicts.
    let report = waylode_lib::engine::agent_bus::scan_parallel_agent_radar_with_peer_refs(
        canon_root.to_str().unwrap(),
        &[
            "refs/waylode/pr/401/head".to_string(),
            "refs/waylode/pr/does-not-exist/head".to_string(),
        ],
    )
    .expect("peer-ref semantic radar scan");
    assert!(report.csr_graph_available, "CSR graph must be available");
    assert!(
        report.odb_merge_conflicts.is_empty(),
        "disjoint files should have zero ODB conflicts: {:?}",
        report.odb_merge_conflicts
    );
    assert!(
        report.semantic_conflicts.iter().any(|c| {
            c.relation == "caller_callee_1hop"
                && (c.worktree_b == "peer-ref:refs/waylode/pr/401/head"
                    || c.worktree_a == "peer-ref:refs/waylode/pr/401/head")
        }),
        "expected 1-hop semantic conflict against peer-ref PR #401: {:?}",
        report.semantic_conflicts
    );
    // Nothing was checked out, and no ref or object was written.
    assert_eq!(repository_state(&repo), before);
    assert!(!repo.join(".git/worktrees").exists());
}
