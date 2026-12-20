// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! End-to-end headless integration tests for the DevMap merge-queue planner
//! wired into `LandQueueRegistry` and the `waylode-mcp` server.

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use devmap_query::{
    plan_merge_queue_from_targets, ExternalConflictPair, MergeQueuePlanOptions,
    PrecollectedMergeTarget, RoaringBitmap, SemanticSymbolRef, TargetConflictDelta,
};
use devmap_store::{
    write_csr_sidecar, CsrBuildInput, EdgeKind, EdgeRow, FileRow, IndexStatus, NodeKind, NodeRow,
    Store,
};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use waylode_lib::engine::land_queue::{LandError, LandQueueConfig, LandQueueRegistry, LandRequest};
use waylode_lib::procguard::LockedSpawn;

fn mcp_bin() -> &'static str {
    env!("CARGO_BIN_EXE_waylode-mcp")
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed in {}: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonicalize");
    git_ok(&root, &["init", "-b", "main"]);
    git_ok(&root, &["config", "user.name", "MergeQueue Test"]);
    git_ok(&root, &["config", "user.email", "merge-queue@example.com"]);
    git_ok(&root, &["config", "commit.gpgsign", "false"]);
    std::fs::write(root.join("README.md"), "base\n").expect("write README");
    git_ok(&root, &["add", "README.md"]);
    git_ok(&root, &["commit", "-m", "initial"]);
    (dir, root)
}

fn seed_caller_callee_repo() -> (tempfile::TempDir, PathBuf, String, String, String) {
    let (dir, root) = init_repo();
    std::fs::create_dir_all(root.join("src")).expect("mkdir src");
    let callee_src = "pub fn probe_callee() -> i32 {\n    1\n}\n";
    let caller_src =
        "use crate::callee::probe_callee;\npub fn probe_caller() -> i32 {\n    probe_callee() + 1\n}\n";
    std::fs::write(root.join("src/callee.rs"), callee_src).expect("write callee");
    std::fs::write(root.join("src/caller.rs"), caller_src).expect("write caller");
    git_ok(&root, &["add", "src/callee.rs", "src/caller.rs"]);
    git_ok(&root, &["commit", "-m", "add callee and caller"]);
    let base_sha = git_ok(&root, &["rev-parse", "HEAD"]);

    // Seed DevMap SQLite + CSR sidecar at the repo's expected devmap_db_path.
    let db_path = waylode_lib::codeintel::devmap_db_path(&root.to_string_lossy());
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir devmap");
    }
    let mut store = Store::open(&db_path).expect("open devmap store");
    let gen = store.start_generation().expect("start gen");
    let f_callee = FileRow {
        path: "src/callee.rs".into(),
        language: "rust".into(),
        hash: [1u8; 32],
        size_bytes: callee_src.len() as u64,
        mtime_ns: 1,
        index_status: IndexStatus::Ok,
        error_message: None,
    };
    let f_caller = FileRow {
        path: "src/caller.rs".into(),
        language: "rust".into(),
        hash: [2u8; 32],
        size_bytes: caller_src.len() as u64,
        mtime_ns: 1,
        index_status: IndexStatus::Ok,
        error_message: None,
    };
    let callee_node = NodeRow {
        id: "rust:src/callee.rs:fn:probe_callee:1".into(),
        kind: NodeKind::Function,
        name: "probe_callee".into(),
        qualified_name: "callee::probe_callee".into(),
        file_path: "src/callee.rs".into(),
        span_start: 0,
        span_end: callee_src.len() as u32,
        line_start: 1,
        line_end: 3,
        language: "rust".into(),
        visibility: Some("pub".into()),
        signature: Some("pub fn probe_callee() -> i32".into()),
        doc_comment: None,
        body_hash: Some([11u8; 32]),
    };
    let caller_node = NodeRow {
        id: "rust:src/caller.rs:fn:probe_caller:2".into(),
        kind: NodeKind::Function,
        name: "probe_caller".into(),
        qualified_name: "caller::probe_caller".into(),
        file_path: "src/caller.rs".into(),
        span_start: 0,
        span_end: caller_src.len() as u32,
        line_start: 2,
        line_end: 4,
        language: "rust".into(),
        visibility: Some("pub".into()),
        signature: Some("pub fn probe_caller() -> i32".into()),
        doc_comment: None,
        body_hash: Some([22u8; 32]),
    };
    let edge = EdgeRow {
        source_id: caller_node.id.clone(),
        target_id: callee_node.id.clone(),
        kind: EdgeKind::Calls,
        confidence: 0.95,
        rung: 1,
        file_path: "src/caller.rs".into(),
        line: 3,
        metadata: None,
    };
    store
        .write_generation_data(
            gen,
            &[f_callee, f_caller],
            &[callee_node.clone(), caller_node.clone()],
            &[edge],
            &[],
        )
        .expect("write gen");
    store
        .commit_generation_with_head(gen, Some(&base_sha))
        .expect("commit gen");

    let csr_path = db_path.with_extension("csr");
    let mut node_to_idx = HashMap::new();
    node_to_idx.insert(callee_node.id.clone(), 0u32);
    node_to_idx.insert(caller_node.id.clone(), 1u32);
    let csr_input = CsrBuildInput {
        generation: gen,
        node_count: 2,
        node_digests: vec![101, 202],
        node_kind_tags: vec![0, 0],
        edges: vec![(1, 0, EdgeKind::Calls as u8, 240, 1)],
    };
    write_csr_sidecar(&csr_path, &csr_input, &node_to_idx).expect("write csr");

    // Branch `callee` modifies src/callee.rs.
    git_ok(&root, &["checkout", "-b", "callee"]);
    std::fs::write(
        root.join("src/callee.rs"),
        "pub fn probe_callee() -> i32 {\n    42\n}\n",
    )
    .expect("edit callee");
    git_ok(&root, &["add", "src/callee.rs"]);
    git_ok(&root, &["commit", "-m", "update probe_callee"]);
    let callee_oid = git_ok(&root, &["rev-parse", "HEAD"]);

    // Branch `caller` modifies src/caller.rs.
    git_ok(&root, &["checkout", "main"]);
    git_ok(&root, &["checkout", "-b", "caller"]);
    std::fs::write(
        root.join("src/caller.rs"),
        "use crate::callee::probe_callee;\npub fn probe_caller() -> i32 {\n    probe_callee() + 10\n}\n",
    )
    .expect("edit caller");
    git_ok(&root, &["add", "src/caller.rs"]);
    git_ok(&root, &["commit", "-m", "update probe_caller"]);
    let caller_oid = git_ok(&root, &["rev-parse", "HEAD"]);

    git_ok(&root, &["checkout", "main"]);
    (dir, root, base_sha, callee_oid, caller_oid)
}

fn mock_target(
    name: &str,
    dirty_nodes: &[u32],
    blast_radius: usize,
    touched_files: &[&str],
) -> PrecollectedMergeTarget {
    let mut dirty = RoaringBitmap::new();
    let mut node_symbols = HashMap::new();
    for &idx in dirty_nodes {
        dirty.insert(idx);
        node_symbols.insert(
            idx,
            SemanticSymbolRef {
                node_id: format!("node:{idx}"),
                name: format!("sym_{idx}"),
                qualified_name: format!("mod::sym_{idx}"),
                file_path: touched_files
                    .first()
                    .copied()
                    .unwrap_or("src/lib.rs")
                    .to_string(),
                line_start: 1,
                line_end: 5,
            },
        );
    }
    PrecollectedMergeTarget {
        target: name.to_string(),
        merge_base: Some("deadbeef".to_string()),
        dirty,
        node_symbols,
        delta: TargetConflictDelta::default(),
        touched_files: touched_files.iter().map(|s| s.to_string()).collect(),
        blast_radius,
        truncated: false,
    }
}

fn call_mcp_tools(requests: &[Value]) -> Vec<Value> {
    let log_dir = tempfile::tempdir().expect("log dir");
    let mut child = Command::new(mcp_bin())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GITPULSE_LOG_DIR", log_dir.path())
        .spawn_locked()
        .expect("spawn waylode-mcp");

    let mut stdin = child.stdin.take().expect("stdin");
    let stdout = child.stdout.take().expect("stdout");
    for req in requests {
        writeln!(stdin, "{}", serde_json::to_string(req).unwrap()).expect("write req");
    }
    drop(stdin);

    let reader = BufReader::new(stdout);
    let mut responses = Vec::new();
    for line in reader.lines() {
        let line = line.expect("read line");
        if line.trim().is_empty() {
            continue;
        }
        responses.push(serde_json::from_str::<Value>(&line).expect("json response"));
    }
    let _ = child.wait();
    responses
}

#[test]
fn devmap_query_enforces_hard_topological_order_and_cycle_determinism() {
    // 1) Hard topological order: low-risk caller (node 1) calls high-risk callee (node 0).
    let dir = tempfile::tempdir().expect("tempdir");
    let csr_path = dir.path().join("hard_topo.csr");
    let mut node_to_idx = HashMap::new();
    node_to_idx.insert("n0".into(), 0);
    node_to_idx.insert("n1".into(), 1);
    let csr_input = CsrBuildInput {
        generation: 1,
        node_count: 2,
        node_digests: vec![1, 2],
        node_kind_tags: vec![0, 0],
        edges: vec![(1, 0, EdgeKind::Calls as u8, 255, 1)],
    };
    write_csr_sidecar(&csr_path, &csr_input, &node_to_idx).expect("write csr");
    let csr = devmap_store::CsrGraphReader::open(&csr_path).expect("open csr");

    let targets = vec![
        mock_target("low_risk_caller", &[1], 1, &["src/caller.rs"]),
        mock_target("high_risk_callee", &[0], 50, &["src/callee.rs"]),
    ];
    let report = plan_merge_queue_from_targets(
        &csr,
        1,
        Some("base".into()),
        targets,
        &MergeQueuePlanOptions::default(),
    );
    assert!(report.verified);
    assert_eq!(
        report.recommended_order,
        vec!["high_risk_callee", "low_risk_caller"]
    );
    let callee = report
        .targets
        .iter()
        .find(|t| t.target == "high_risk_callee")
        .unwrap();
    let caller = report
        .targets
        .iter()
        .find(|t| t.target == "low_risk_caller")
        .unwrap();
    assert!(callee.risk_score > caller.risk_score);
    assert!(callee.batch_index < caller.batch_index);

    // 2) Independent sorting (risk_score, conflict_degree, lexical) + deterministic cycle breaking.
    let cycle_csr_path = dir.path().join("cycle.csr");
    let mut map2 = HashMap::new();
    for i in 0..5u32 {
        map2.insert(format!("c{i}"), i);
    }
    let cycle_input = CsrBuildInput {
        generation: 2,
        node_count: 5,
        node_digests: vec![10, 20, 30, 40, 50],
        node_kind_tags: vec![0; 5],
        edges: vec![
            (0, 1, EdgeKind::Calls as u8, 255, 1),
            (1, 0, EdgeKind::Calls as u8, 255, 1),
        ],
    };
    write_csr_sidecar(&cycle_csr_path, &cycle_input, &map2).expect("write cycle csr");
    let cycle_csr = devmap_store::CsrGraphReader::open(&cycle_csr_path).expect("open cycle csr");

    let items = vec![
        mock_target("indep_b", &[2], 5, &["src/b.rs"]),
        mock_target("indep_a", &[3], 5, &["src/a.rs"]),
        mock_target("indep_low", &[4], 1, &["src/low.rs"]),
        mock_target("cyc_z", &[0], 1, &["src/z.rs"]),
        mock_target("cyc_a", &[1], 20, &["src/ca.rs"]),
    ];
    let cyc_report = plan_merge_queue_from_targets(
        &cycle_csr,
        2,
        Some("base".into()),
        items,
        &MergeQueuePlanOptions::default(),
    );
    let pos = |name: &str| {
        cyc_report
            .recommended_order
            .iter()
            .position(|t| t == name)
            .expect(name)
    };
    assert!(pos("indep_low") < pos("indep_a"));
    assert!(pos("indep_a") < pos("indep_b"));
    assert!(pos("cyc_a") < pos("cyc_z"));
}

#[test]
fn land_queue_lands_callee_before_caller_and_preserves_caller_input_order() {
    let (_dir, root, _base_sha, callee_oid, caller_oid) = seed_caller_callee_repo();
    let reg = LandQueueRegistry::new(LandQueueConfig::default());
    let mut caller_req = LandRequest::new(&root, "caller", "main", &caller_oid);
    caller_req.verify_in_scratch = false;
    let mut callee_req = LandRequest::new(&root, "callee", "main", &callee_oid);
    callee_req.verify_in_scratch = false;
    let results = reg.submit_batch_with_plan(vec![caller_req, callee_req]);
    assert_eq!(results.len(), 2);
    let (caller_res, caller_meta) = &results[0];
    let (callee_res, callee_meta) = &results[1];
    let caller_out = caller_res.as_ref().expect("caller lands");
    let callee_out = callee_res.as_ref().expect("callee lands");
    assert_eq!(caller_out.branch, "caller");
    assert_eq!(callee_out.branch, "callee");
    assert!(caller_meta.plan_applied);
    assert!(callee_meta.plan_applied);
    assert!(
        callee_meta.batch_index.unwrap() < caller_meta.batch_index.unwrap(),
        "callee batch {:?} must precede caller batch {:?}",
        callee_meta.batch_index,
        caller_meta.batch_index
    );

    // Verify commit history on main has callee as an ancestor of caller's merge commit.
    let status = Command::new("git")
        .args([
            "merge-base",
            "--is-ancestor",
            &callee_out.landed_oid,
            &caller_out.landed_oid,
        ])
        .current_dir(&root)
        .status_locked()
        .expect("merge-base");
    assert!(
        status.success(),
        "callee must land before caller in git history"
    );
}

#[test]
fn land_queue_external_conflict_feedback_and_missing_or_stale_csr_fallback() {
    // Part A: conflicting pair + unaffected clean lane.
    let (_dir_a, root_a) = init_repo();
    std::fs::write(root_a.join("shared.txt"), "line1\n").expect("write shared");
    git_ok(&root_a, &["add", "shared.txt"]);
    git_ok(&root_a, &["commit", "-m", "add shared"]);

    git_ok(&root_a, &["checkout", "-b", "conflict_a"]);
    std::fs::write(root_a.join("shared.txt"), "from_a\n").expect("write a");
    git_ok(&root_a, &["add", "shared.txt"]);
    git_ok(&root_a, &["commit", "-m", "a"]);
    let a_oid = git_ok(&root_a, &["rev-parse", "HEAD"]);

    git_ok(&root_a, &["checkout", "main"]);
    git_ok(&root_a, &["checkout", "-b", "clean_lane"]);
    std::fs::write(root_a.join("clean.txt"), "clean\n").expect("write clean");
    git_ok(&root_a, &["add", "clean.txt"]);
    git_ok(&root_a, &["commit", "-m", "clean"]);
    let clean_oid = git_ok(&root_a, &["rev-parse", "HEAD"]);

    git_ok(&root_a, &["checkout", "main"]);
    git_ok(&root_a, &["checkout", "-b", "conflict_b"]);
    std::fs::write(root_a.join("shared.txt"), "from_b\n").expect("write b");
    git_ok(&root_a, &["add", "shared.txt"]);
    git_ok(&root_a, &["commit", "-m", "b"]);
    let b_oid = git_ok(&root_a, &["rev-parse", "HEAD"]);
    git_ok(&root_a, &["checkout", "main"]);

    let reg = LandQueueRegistry::new(LandQueueConfig::default());
    let mut req_a = LandRequest::new(&root_a, "conflict_a", "main", &a_oid);
    req_a.verify_in_scratch = false;
    let mut req_clean = LandRequest::new(&root_a, "clean_lane", "main", &clean_oid);
    req_clean.verify_in_scratch = false;
    let mut req_b = LandRequest::new(&root_a, "conflict_b", "main", &b_oid);
    req_b.verify_in_scratch = false;
    let results = reg.submit_batch_with_plan(vec![req_a, req_clean, req_b]);
    assert!(results[0].0.is_ok(), "conflict_a should land");
    assert!(results[1].0.is_ok(), "clean_lane should land");
    assert!(
        matches!(results[2].0, Err(LandError::Conflict { .. })),
        "conflict_b should fail with Conflict, got {:?}",
        results[2].0
    );
    // Missing DevMap store should degrade safely to FIFO without errors.
    assert!(!results[0].1.plan_applied);
    assert!(results[0].1.degraded_reason.is_some());

    // Part B: stale CSR sidecar degrades safely to FIFO.
    let (_dir_b, root_b, _base, callee_oid, caller_oid) = seed_caller_callee_repo();
    std::fs::write(root_b.join("advance.txt"), "advance main\n").expect("advance");
    git_ok(&root_b, &["add", "advance.txt"]);
    git_ok(
        &root_b,
        &["commit", "-m", "advance main past CSR base_head_sha"],
    );

    let mut caller_req = LandRequest::new(&root_b, "caller", "main", &caller_oid);
    caller_req.verify_in_scratch = false;
    let mut callee_req = LandRequest::new(&root_b, "callee", "main", &callee_oid);
    callee_req.verify_in_scratch = false;
    let stale_results = reg.submit_batch_with_plan(vec![caller_req, callee_req]);
    assert!(stale_results[0].0.is_ok());
    assert!(stale_results[1].0.is_ok());
    assert!(!stale_results[0].1.plan_applied);
    assert!(stale_results[0].1.degraded_reason.is_some());
}

#[test]
fn mcp_merge_queue_plan_and_worktree_merge_batch_surface_plan_metadata() {
    let (_dir, root, base_sha, _callee_oid, _caller_oid) = seed_caller_callee_repo();
    let repo_str = root.to_string_lossy().to_string();

    // 0) Untrusted repo is refused by the repository trust gate.
    let untrusted_resp = call_mcp_tools(&[json!({
        "jsonrpc": "2.0",
        "id": 99,
        "method": "tools/call",
        "params": {
            "name": "waylode_merge_queue_plan",
            "arguments": {
                "repo_path": repo_str,
                "target_branch": "main",
                "targets": ["caller", "callee"]
            }
        }
    })]);
    assert_eq!(untrusted_resp[0]["result"]["isError"], json!(true));

    // Trust repo for subsequent read-only planning and batch landing tests.
    waylode_lib::repository_trust::trust_repo(&root).expect("trust repo");

    // 1) Read-only waylode_merge_queue_plan works without mutating repo state.
    let responses = call_mcp_tools(&[
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "waylode_merge_queue_plan",
                "arguments": {
                    "repo_path": repo_str,
                    "target_branch": "main",
                    "targets": ["caller", "callee"],
                    "budget_ms": 5000
                }
            }
        }),
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "waylode_merge_queue_plan",
                "arguments": {
                    "repo_path": repo_str,
                    "target_branch": "main",
                    "targets": ["caller", "callee"],
                    "external_conflicts": [{
                        "target_a": "caller",
                        "target_b": "callee",
                        "source": "git_merge_tree",
                        "paths": ["src/shared.rs"]
                    }],
                    "budget_ms": 5000
                }
            }
        }),
    ]);

    let by_id = |id: i64| -> Value {
        let resp = responses
            .iter()
            .find(|r| r["id"] == id)
            .unwrap_or_else(|| panic!("missing response {id}: {responses:?}"));
        assert_ne!(
            resp["result"]["isError"],
            json!(true),
            "tool call {id} failed: {resp}"
        );
        let text = resp["result"]["content"][0]["text"]
            .as_str()
            .expect("text content");
        serde_json::from_str(text).expect("parse tool json")
    };

    let plan1 = by_id(1);
    assert_eq!(plan1["verified"], json!(true));
    assert_eq!(plan1["status"], json!("conflicts"));
    assert_eq!(plan1["recommended_order"], json!(["callee", "caller"]));
    assert_eq!(plan1["compatible_batches"].as_array().unwrap().len(), 2);
    assert_eq!(git_ok(&root, &["rev-parse", "HEAD"]), base_sha);

    let plan2 = by_id(2);
    assert_eq!(plan2["verified"], json!(true));
    let matrix = plan2["conflict_matrix"].as_array().unwrap();
    assert!(
        matrix
            .iter()
            .any(|e| e["git_merge_tree_conflict"] == json!(true)),
        "expected external conflict in conflict_matrix: {matrix:?}"
    );

    // 2) Missing DevMap store returns fail-closed degraded MergeQueuePlanReport.
    let (_plain_dir, plain_root) = init_repo();
    waylode_lib::repository_trust::trust_repo(&plain_root).expect("trust plain repo");
    let plain_resp = call_mcp_tools(&[json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "waylode_merge_queue_plan",
            "arguments": {
                "repo_path": plain_root.to_string_lossy(),
                "targets": ["main"]
            }
        }
    })]);
    let plain_text = plain_resp[0]["result"]["content"][0]["text"]
        .as_str()
        .expect("plain text");
    let plain_plan: Value = serde_json::from_str(plain_text).expect("parse plain plan");
    assert_eq!(plain_plan["status"], json!("degraded"));
    assert_eq!(plain_plan["verified"], json!(false));
    assert!(plain_plan["degraded_reason"].as_str().is_some());

    // 3) Call waylode_worktree_merge_batch to verify caller input order + plan metadata.
    let merge_resp = call_mcp_tools(&[json!({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {
            "name": "waylode_worktree_merge_batch",
            "arguments": {
                "repo_path": root.to_string_lossy(),
                "target_branch": "main",
                "lanes": [
                    { "branch": "caller", "verify_in_scratch": false },
                    { "branch": "callee", "verify_in_scratch": false }
                ]
            }
        }
    })]);
    assert_ne!(
        merge_resp[0]["result"]["isError"],
        json!(true),
        "waylode_worktree_merge_batch failed: {merge_resp:?}"
    );
    let merge_text = merge_resp[0]["result"]["content"][0]["text"]
        .as_str()
        .expect("merge text");
    let merge_val: Value = serde_json::from_str(merge_text).expect("parse merge json");
    assert_eq!(merge_val["ok"], json!(true));
    assert_eq!(merge_val["plan_applied"], json!(true));
    let outcomes = merge_val["outcomes"].as_array().unwrap();
    assert_eq!(outcomes.len(), 2);
    // Caller input order preserved: [caller, callee].
    assert_eq!(outcomes[0]["branch"], json!("caller"));
    assert_eq!(outcomes[1]["branch"], json!("callee"));
    assert!(
        outcomes[1]["plan_batch_index"].as_u64().unwrap()
            < outcomes[0]["plan_batch_index"].as_u64().unwrap(),
        "callee batch index must be lower than caller batch index: {outcomes:?}"
    );
}
