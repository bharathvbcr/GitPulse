// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration regression tests for topological callee-before-caller ordering in
//! the Waylode merge queue (`plan_merge_queue_report`, `plan_remaining_lanes`,
//! and speculative land-queue execution).
//!
//! These tests fail immediately if a future vendor sync reintroduces the
//! `risk_score`-before-`topo_rank` ordering inversion fixed in DevCouncil PR #850.

mod common;

use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use waylode_lib::engine::land_queue::{
    plan_merge_queue_report, LandQueueConfig, LandQueueRegistry, LandRequest,
};
use waylode_lib::procguard::LockedSpawn;

fn git_stdout(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn is_ancestor(repo: &Path, ancestor: &str, descendant: &str) -> bool {
    Command::new("git")
        .args(["merge-base", "--is-ancestor", ancestor, descendant])
        .current_dir(repo)
        .output_locked()
        .expect("spawn git merge-base")
        .status
        .success()
}

fn make_branch_commit(
    repo: &Path,
    branch: &str,
    rel_path: &str,
    contents: &str,
    base_oid: &str,
) -> String {
    common::run_git(repo, &["checkout", "-q", "-B", branch, base_oid]);
    let target = repo.join(rel_path);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).expect("create parent dirs");
    }
    std::fs::write(&target, contents).expect("write branch file");
    common::run_git(repo, &["add", rel_path]);
    common::run_git(repo, &["commit", "-q", "-m", branch]);
    git_stdout(repo, &["rev-parse", "HEAD"])
}

/// Seeds a temporary Git repository with a DevMap SQLite store + CSR sidecar
/// where two leaf callers (`src/caller_1.rs`, `src/caller_2.rs`) both call a
/// shared upstream callee (`src/callee.rs`). Because two callers depend on
/// `probe_callee`, the callee naturally has higher `blast_radius`,
/// `conflict_degree`, and `risk_score` than either leaf caller.
fn seed_shared_callee_dag_repo() -> (tempfile::TempDir, String, String, String, String) {
    common::unmetered_spawns();

    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    common::run_git(repo, &["init", "-q", "-b", "integration"]);
    common::run_git(repo, &["config", "--local", "commit.gpgsign", "false"]);

    std::fs::create_dir_all(repo.join("src")).expect("create src dir");
    let caller_1_src = "pub fn probe_caller_1() -> i32 { crate::callee::probe_callee() }\n";
    let caller_2_src = "pub fn probe_caller_2() -> i32 { crate::callee::probe_callee() }\n";
    let callee_src = "pub fn probe_callee() -> i32 { 1 }\n";
    std::fs::write(repo.join("src/caller_1.rs"), caller_1_src).expect("write caller_1");
    std::fs::write(repo.join("src/caller_2.rs"), caller_2_src).expect("write caller_2");
    std::fs::write(repo.join("src/callee.rs"), callee_src).expect("write callee");
    common::run_git(repo, &["add", "."]);
    common::run_git(repo, &["commit", "-q", "-m", "initial"]);

    let canon = repo.canonicalize().expect("canonicalize repo");
    let base_sha = git_stdout(&canon, &["rev-parse", "HEAD"]);
    let scanned = devmap_extract::scan_tree(&canon).expect("scan_tree");
    let hashes: BTreeMap<String, u64> = scanned
        .file_hashes()
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity("rust");
    let engine_json = serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
        grammar: "rust".to_string(),
        grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
    })
    .expect("serialize engine_json");

    let db = waylode_lib::codeintel::devmap_db_path(&canon.to_string_lossy());
    std::fs::create_dir_all(db.parent().expect("db parent")).expect("create db dir");
    let store = devmap_store::Store::open(&db).expect("open devmap store");
    store.bind_repo_root(&canon).expect("bind repo root");
    drop(store);

    let root_str = canon.to_string_lossy().into_owned();
    let conn = rusqlite::Connection::open(&db).expect("open sqlite");
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 0.0, ?1, ?2, ?3)",
        (
            &base_sha,
            r#"{"total_files":3,"total_symbols":3,"total_edges":2,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#,
            &root_str,
        ),
    )
    .expect("insert generation");
    conn.execute(
        "UPDATE generations SET analysis_json = json_set(analysis_json, '$.resolver_epoch', ?1)",
        [devmap_resolve::resolver::RESOLUTION_REUSE_EPOCH],
    )
    .expect("stamp resolver epoch");

    let entries = [
        (
            "src/caller_1.rs",
            "probe_caller_1",
            caller_1_src.len() as i64,
        ),
        (
            "src/caller_2.rs",
            "probe_caller_2",
            caller_2_src.len() as i64,
        ),
        ("src/callee.rs", "probe_callee", callee_src.len() as i64),
    ];
    for (idx, (path, sym, span_end)) in entries.iter().enumerate() {
        let id = (idx + 1) as i64;
        let raw_hash = *hashes.get(*path).expect("scanned hash");
        conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, *path))
            .expect("insert path");
        let extraction_json = serde_json::json!({
            "file_path": *path,
            "language": "rust",
            "content_hash": raw_hash,
            "parse_outcome": "Clean",
            "symbols": [{
                "name": *sym,
                "qualified_name": format!("{path}::{sym}"),
                "kind": "Function",
                "span": { "start_byte": 0, "end_byte": *span_end as usize },
                "is_exported": true
            }],
            "imports": [],
            "calls": []
        })
        .to_string();
        conn.execute(
            "INSERT INTO file_payloads
               (payload_id, file_id, content_hash, language,
                parse_outcome_json, engine_json, extraction_json,
                entry_wiring_json, grammar_version, analyzer_version)
             VALUES (?1, ?1, ?2, 'rust', '\"Clean\"', ?3, ?4, '[]', ?5, ?6)",
            (
                id,
                raw_hash as i64,
                &engine_json,
                &extraction_json,
                &grammar_ver,
                &analyzer_ver,
            ),
        )
        .expect("insert file_payloads");
        conn.execute(
            "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
             VALUES (?1, ?1, 1, NULL)",
            [id],
        )
        .expect("insert file_rows");
        let qname = format!("{path}::{sym}");
        conn.execute(
            "INSERT INTO payload_nodes
               (payload_id, ord_in_file, name, qualified_name, kind,
                span_start, span_end, is_exported)
             VALUES (?1, 0, ?2, ?3, 'Function', 0, ?4, 1)",
            (id, *sym, &qname, *span_end),
        )
        .expect("insert payload_nodes");
        conn.execute(
            "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
             VALUES (?1, ?2, ?3, ?4)",
            (id << 24, *sym, &qname, *path),
        )
        .expect("insert nodes_fts");
    }
    conn.execute(
        "INSERT INTO edge_rows
           (edge_id, source_file_id, target_file_id,
            source_symbol, target_symbol, edge_kind, confidence,
            valid_from, valid_to)
         VALUES
           (0, 1, 3, 'probe_caller_1', 'probe_callee', 'Calls', 0.95, 1, NULL),
           (1, 2, 3, 'probe_caller_2', 'probe_callee', 'Calls', 0.95, 1, NULL)",
        [],
    )
    .expect("insert edge_rows");
    drop(conn);

    let store = devmap_store::Store::open(&db).expect("reopen devmap store");
    let (_, edge_index) = store
        .generation_edges_with_id()
        .expect("read generation edges")
        .expect("generation edges present");
    let csr_path = devmap_store::Store::csr_sidecar_path(&db);
    edge_index
        .to_csr_writer()
        .write_to_file(&csr_path)
        .expect("write csr sidecar");
    drop(store);

    let caller_1_oid = make_branch_commit(
        repo,
        "feat/caller-1",
        "src/caller_1.rs",
        "pub fn probe_caller_1() -> i32 { crate::callee::probe_callee() + 10 }\n",
        &base_sha,
    );
    let caller_2_oid = make_branch_commit(
        repo,
        "feat/caller-2",
        "src/caller_2.rs",
        "pub fn probe_caller_2() -> i32 { crate::callee::probe_callee() + 20 }\n",
        &base_sha,
    );
    let callee_oid = make_branch_commit(
        repo,
        "feat/callee",
        "src/callee.rs",
        "pub fn probe_callee() -> i32 { 42 }\n",
        &base_sha,
    );
    common::run_git(repo, &["checkout", "-q", "integration"]);

    (dir, base_sha, caller_1_oid, caller_2_oid, callee_oid)
}

fn unverified_request(repo: &Path, branch: &str, oid: &str) -> LandRequest {
    let mut req = LandRequest::new(repo, branch, "integration", oid);
    req.verify_in_scratch = false;
    req
}

#[test]
fn plan_merge_queue_report_places_higher_risk_callee_before_callers() {
    let (dir, base_sha, caller_1_oid, caller_2_oid, callee_oid) = seed_shared_callee_dag_repo();
    let repo_str = dir.path().to_str().expect("repo path str");

    let targets = vec![
        caller_1_oid.clone(),
        caller_2_oid.clone(),
        callee_oid.clone(),
    ];
    let report = plan_merge_queue_report(repo_str, Some(&base_sha), &targets, vec![], None)
        .expect("plan_merge_queue_report");

    assert!(
        report.verified,
        "expected verified report, got status={} degraded_reason={:?}",
        report.status, report.degraded_reason
    );

    let callee_target = report
        .targets
        .iter()
        .find(|t| t.target == callee_oid)
        .expect("callee target");
    let caller_1_target = report
        .targets
        .iter()
        .find(|t| t.target == caller_1_oid)
        .expect("caller_1 target");
    let caller_2_target = report
        .targets
        .iter()
        .find(|t| t.target == caller_2_oid)
        .expect("caller_2 target");

    assert!(
        callee_target.risk_score > caller_1_target.risk_score
            && callee_target.risk_score > caller_2_target.risk_score,
        "shared callee must have strictly higher risk_score ({}) than leaf callers ({}, {})",
        callee_target.risk_score,
        caller_1_target.risk_score,
        caller_2_target.risk_score
    );
    assert!(
        callee_target.conflict_degree > caller_1_target.conflict_degree
            && callee_target.conflict_degree > caller_2_target.conflict_degree,
        "shared callee must have strictly higher conflict_degree ({}) than leaf callers ({}, {})",
        callee_target.conflict_degree,
        caller_1_target.conflict_degree,
        caller_2_target.conflict_degree
    );

    // recommended_order must place the shared callee strictly ahead of both callers.
    assert_eq!(
        report.recommended_order.first().map(String::as_str),
        Some(callee_oid.as_str()),
        "callee must be first in recommended_order, got {:?}",
        report.recommended_order
    );

    // compatible_batches must place callee in batch 0 and both callers in batch 1.
    assert_eq!(
        report.compatible_batches.len(),
        2,
        "expected 2 compatible batches, got {:?}",
        report.compatible_batches
    );
    assert_eq!(report.compatible_batches[0].targets, vec![callee_oid]);
    let batch_1_set: HashSet<&str> = report.compatible_batches[1]
        .targets
        .iter()
        .map(String::as_str)
        .collect();
    assert_eq!(
        batch_1_set,
        HashSet::from([caller_1_oid.as_str(), caller_2_oid.as_str()])
    );
}

#[test]
fn land_queue_submit_batch_lands_high_risk_callee_in_batch_zero_ahead_of_callers() {
    let (dir, _base_sha, caller_1_oid, caller_2_oid, callee_oid) = seed_shared_callee_dag_repo();
    let repo = dir.path();

    let reg = Arc::new(LandQueueRegistry::new(LandQueueConfig {
        window: Duration::from_millis(40),
        ..Default::default()
    }));

    // Submit in reverse topological order: [caller_1, caller_2, callee].
    let results = reg.submit_batch_with_plan(vec![
        unverified_request(repo, "feat/caller-1", &caller_1_oid),
        unverified_request(repo, "feat/caller-2", &caller_2_oid),
        unverified_request(repo, "feat/callee", &callee_oid),
    ]);
    assert_eq!(results.len(), 3);

    let (c1_res, c1_meta) = &results[0];
    let (c2_res, c2_meta) = &results[1];
    let (callee_res, callee_meta) = &results[2];
    let c1_out = c1_res.as_ref().expect("caller-1 should land");
    let c2_out = c2_res.as_ref().expect("caller-2 should land");
    let callee_out = callee_res.as_ref().expect("callee should land");

    assert!(callee_meta.plan_applied);
    assert!(c1_meta.plan_applied);
    assert!(c2_meta.plan_applied);
    assert_eq!(callee_meta.batch_index, Some(0));
    assert_eq!(c1_meta.batch_index, Some(1));
    assert_eq!(c2_meta.batch_index, Some(1));

    assert!(
        is_ancestor(repo, &callee_out.landed_oid, &c1_out.landed_oid),
        "callee commit must be an ancestor of caller-1 on main"
    );
    assert!(
        is_ancestor(repo, &callee_out.landed_oid, &c2_out.landed_oid),
        "callee commit must be an ancestor of caller-2 on main"
    );
}

#[test]
fn speculative_land_queue_preserves_callee_before_caller_order() {
    let (dir, _base_sha, caller_1_oid, caller_2_oid, callee_oid) = seed_shared_callee_dag_repo();
    let repo = dir.path();

    let reg = Arc::new(LandQueueRegistry::new(LandQueueConfig {
        window: Duration::from_millis(40),
        speculative_train_enabled: true,
        speculative_train_depth: 2,
        speculative_lookahead: true,
        ..Default::default()
    }));

    // Submit coupled callers ahead of shared callee with speculative pipelining enabled.
    let results = reg.submit_batch_with_plan(vec![
        unverified_request(repo, "feat/caller-1", &caller_1_oid),
        unverified_request(repo, "feat/caller-2", &caller_2_oid),
        unverified_request(repo, "feat/callee", &callee_oid),
    ]);
    assert_eq!(results.len(), 3);

    let (c1_res, c1_meta) = &results[0];
    let (c2_res, c2_meta) = &results[1];
    let (callee_res, callee_meta) = &results[2];
    let c1_out = c1_res.as_ref().expect("caller-1 should land");
    let c2_out = c2_res.as_ref().expect("caller-2 should land");
    let callee_out = callee_res.as_ref().expect("callee should land");

    assert!(callee_meta.plan_applied);
    assert!(c1_meta.plan_applied);
    assert!(c2_meta.plan_applied);
    assert_eq!(callee_meta.batch_index, Some(0));
    assert_eq!(c1_meta.batch_index, Some(1));
    assert_eq!(c2_meta.batch_index, Some(1));

    assert!(
        is_ancestor(repo, &callee_out.landed_oid, &c1_out.landed_oid),
        "callee commit must precede caller-1 even with speculative pipelining enabled"
    );
    assert!(
        is_ancestor(repo, &callee_out.landed_oid, &c2_out.landed_oid),
        "callee commit must precede caller-2 even with speculative pipelining enabled"
    );
}
