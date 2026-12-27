// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless-compatible integration tests for Study 009 (`research-semantic-collision`).
//!
//! Runs with:
//! `cargo test --no-default-features --features research-semantic-collision --test research_semantic_collision`

mod common;

use devmap_query::RoaringBitmap;
use rusqlite::Connection;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Duration;
use waylode_lib::codeintel::worktree_overlay::compute_worktree_dirty_nodes_readonly;
use waylode_lib::engine::agent_bus::{
    compute_semantic_conflicts_multihop, preflight_lane_change_multihop,
};
use waylode_lib::engine::research_semantic_collision::{
    call_devmap_breaking_check, call_devmap_diff_check, call_devmap_semantic_conflicts,
    require_runtime_flag_value, BreakingRisk, CsrSymbolTable, MultiHopConfig,
    SemanticCollisionError, SymbolMeta, ENV_FLAG,
};
use waylode_lib::procguard::LockedSpawn;

fn with_env_enabled<F: FnOnce()>(f: F) {
    common::unmetered_spawns();
    let serial = common::env::env_serial();
    let _flag = common::env::bind_env(&serial).set(ENV_FLAG, "1");
    f();
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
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

/// Builds a temp repo with a 3-hop call chain:
/// `entry -> mid -> leaf` plus an unrelated function `sibling` in `src/leaf.rs`.
fn seed_multihop_repo() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let anchor = dir.path();
    git(anchor, &["init", "-q", "-b", "main"]);
    git(anchor, &["config", "user.name", "Waylode Test"]);
    git(anchor, &["config", "user.email", "test@waylode.dev"]);
    fs::create_dir_all(anchor.join("src")).unwrap();

    let leaf_src = concat!(
        "pub fn leaf() -> i32 {\n",
        "    1\n",
        "}\n",
        "\n",
        "pub fn sibling() -> i32 {\n",
        "    9\n",
        "}\n",
    );
    let mid_src = "pub fn mid() -> i32 {\n    leaf() + 1\n}\n";
    let entry_src = "pub fn entry() -> i32 {\n    mid() + 1\n}\n";
    fs::write(anchor.join("src/leaf.rs"), leaf_src).unwrap();
    fs::write(anchor.join("src/mid.rs"), mid_src).unwrap();
    fs::write(anchor.join("src/entry.rs"), entry_src).unwrap();
    git(anchor, &["add", "."]);
    git(anchor, &["commit", "-q", "-m", "seed 2-hop call chain"]);

    let canon = fs::canonicalize(anchor).unwrap();
    let head_sha = git(&canon, &["rev-parse", "HEAD"]);
    common::trust_repo(&canon);
    waylode_lib::devmap::ensure_state_dir_excluded(&canon);

    let leaf_start = leaf_src.find("pub fn leaf").unwrap() as i64;
    let leaf_end = (leaf_src.find("pub fn sibling").unwrap() - 1) as i64;
    let sib_start = leaf_src.find("pub fn sibling").unwrap() as i64;
    let sib_end = leaf_src.len() as i64;

    let db = devmap_query::paths::store_path(&canon);
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let store = devmap_store::Store::open(&db).unwrap();
    store.bind_repo_root(&canon).unwrap();
    drop(store);

    let root_str = canon.to_string_lossy().into_owned();
    let conn = Connection::open(&db).unwrap();
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 0.0, ?1, ?2, ?3)",
        (
            &head_sha,
            r#"{"total_files":3,"total_symbols":4,"total_edges":2,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#,
            &root_str,
        ),
    )
    .unwrap();

    for (id, path) in [
        (1i64, "src/leaf.rs"),
        (2i64, "src/mid.rs"),
        (3i64, "src/entry.rs"),
    ] {
        conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, path))
            .unwrap();
        conn.execute(
            "INSERT INTO file_payloads
               (payload_id, file_id, content_hash, language,
                parse_outcome_json, engine_json, extraction_json,
                entry_wiring_json, grammar_version, analyzer_version)
             VALUES (?1, ?1, ?1, 'rust', '\"Clean\"', '\"ConfigScanner\"', '{}', '[]', 'v1', 'v1')",
            [id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
             VALUES (?1, ?1, 1, NULL)",
            [id],
        )
        .unwrap();
    }

    conn.execute(
        "INSERT INTO payload_nodes
           (payload_id, ord_in_file, name, qualified_name, kind,
            span_start, span_end, is_exported)
         VALUES
           (1, 0, 'leaf', 'src/leaf.rs::leaf', 'Function', ?1, ?2, 1),
           (1, 1, 'sibling', 'src/leaf.rs::sibling', 'Function', ?3, ?4, 1),
           (2, 0, 'mid', 'src/mid.rs::mid', 'Function', 0, ?5, 1),
           (3, 0, 'entry', 'src/entry.rs::entry', 'Function', 0, ?6, 1)",
        (
            leaf_start,
            leaf_end,
            sib_start,
            sib_end,
            mid_src.len() as i64,
            entry_src.len() as i64,
        ),
    )
    .unwrap();

    conn.execute_batch(include_str!("fixtures/devmap_edge_rows.sql"))
        .unwrap();
    conn.execute(
        "INSERT INTO edge_rows
           (edge_id, source_file_id, target_file_id,
            source_symbol, target_symbol, edge_kind, confidence,
            valid_from, valid_to)
         VALUES
           (0, 3, 2, 'entry', 'mid', 'Calls', 0.95, 1, NULL),
           (1, 2, 1, 'mid', 'leaf', 'Calls', 0.95, 1, NULL)",
        [],
    )
    .unwrap();
    drop(conn);

    let _csr = waylode_lib::codeintel::open_repo_csr_graph(&root_str).unwrap();
    (dir, canon)
}

#[test]
fn runtime_env_guard_fails_closed_when_unset() {
    assert_eq!(
        require_runtime_flag_value(None),
        Err(SemanticCollisionError::RuntimeFlagDisabled {
            env_var: ENV_FLAG.to_string(),
        })
    );
    assert_eq!(
        require_runtime_flag_value(Some("0")),
        Err(SemanticCollisionError::RuntimeFlagDisabled {
            env_var: ENV_FLAG.to_string(),
        })
    );
    assert_eq!(require_runtime_flag_value(Some("1")), Ok(()));

    common::unmetered_spawns();
    let serial = common::env::env_serial();
    let _unset = common::env::bind_env(&serial).remove(ENV_FLAG);
    let (_dir, canon) = seed_multihop_repo();
    let store = devmap_store::Store::open(devmap_query::paths::store_path(&canon)).unwrap();
    let csr = store.open_latest_csr_sidecar().unwrap().unwrap();
    let table = CsrSymbolTable::from_store_and_csr(&store, &csr);
    let res =
        compute_semantic_conflicts_multihop(&[], &csr, &table, &MultiHopConfig::default(), None);
    assert!(matches!(
        res,
        Err(SemanticCollisionError::RuntimeFlagDisabled { .. })
    ));
}

#[test]
fn multihop_detects_two_hop_transitive_breaking_edit_with_symbols_and_paths() {
    with_env_enabled(|| {
        let (_dir, canon) = seed_multihop_repo();
        let wt_parent = tempfile::tempdir().unwrap();
        let wt_leaf = wt_parent.path().join("wt-leaf");
        let wt_entry = wt_parent.path().join("wt-entry");
        let wt_sib = wt_parent.path().join("wt-sibling");
        git(
            &canon,
            &[
                "worktree",
                "add",
                "-b",
                "lane/leaf",
                wt_leaf.to_str().unwrap(),
            ],
        );
        git(
            &canon,
            &[
                "worktree",
                "add",
                "-b",
                "lane/entry",
                wt_entry.to_str().unwrap(),
            ],
        );
        git(
            &canon,
            &[
                "worktree",
                "add",
                "-b",
                "lane/sibling",
                wt_sib.to_str().unwrap(),
            ],
        );
        common::trust_repo(&wt_leaf);
        common::trust_repo(&wt_entry);
        common::trust_repo(&wt_sib);

        // wt_leaf edits leaf(); wt_entry edits entry() (2 hops away); wt_sib edits sibling() in src/leaf.rs.
        let leaf_orig = fs::read_to_string(wt_leaf.join("src/leaf.rs")).unwrap();
        fs::write(
            wt_leaf.join("src/leaf.rs"),
            leaf_orig.replace("    1\n", "    42\n"),
        )
        .unwrap();
        let entry_orig = fs::read_to_string(wt_entry.join("src/entry.rs")).unwrap();
        fs::write(
            wt_entry.join("src/entry.rs"),
            entry_orig.replace("mid() + 1", "mid() + 2"),
        )
        .unwrap();
        let sib_orig = fs::read_to_string(wt_sib.join("src/leaf.rs")).unwrap();
        fs::write(
            wt_sib.join("src/leaf.rs"),
            sib_orig.replace("    9\n", "    99\n"),
        )
        .unwrap();

        let scan_leaf =
            compute_worktree_dirty_nodes_readonly(wt_leaf.to_str().unwrap(), Some(&canon)).unwrap();
        let scan_entry =
            compute_worktree_dirty_nodes_readonly(wt_entry.to_str().unwrap(), Some(&canon))
                .unwrap();
        let scan_sib =
            compute_worktree_dirty_nodes_readonly(wt_sib.to_str().unwrap(), Some(&canon)).unwrap();

        let store = devmap_store::Store::open(devmap_query::paths::store_path(&canon)).unwrap();
        let csr = store.open_latest_csr_sidecar().unwrap().unwrap();
        let sym_table = CsrSymbolTable::from_store_and_csr(&store, &csr);

        let overlays = vec![
            (
                wt_leaf.to_string_lossy().into_owned(),
                Some("lane/leaf".to_string()),
                scan_leaf.dirty_nodes,
            ),
            (
                wt_entry.to_string_lossy().into_owned(),
                Some("lane/entry".to_string()),
                scan_entry.dirty_nodes.clone(),
            ),
            (
                wt_sib.to_string_lossy().into_owned(),
                Some("lane/sibling".to_string()),
                scan_sib.dirty_nodes,
            ),
        ];

        let hits = compute_semantic_conflicts_multihop(
            &overlays,
            &csr,
            &sym_table,
            &MultiHopConfig::default(),
            Some(&canon),
        )
        .expect("multihop conflicts");

        // Exactly ONE collision: wt_leaf <-> wt_entry (2 hops: entry -> mid -> leaf).
        // Zero false positives for wt_sib (disjoint hunk in src/leaf.rs)!
        assert_eq!(
            hits.len(),
            1,
            "expected only (leaf, entry) 2-hop conflict and zero sibling false positives; got {hits:?}"
        );
        let hit = &hits[0];
        assert_eq!(hit.relation, "transitive_khop");
        assert_eq!(hit.breaking_risk, BreakingRisk::TransitiveMultiHop);
        assert_eq!(hit.min_hop_distance, 2);
        assert_eq!(hit.transitive_khop_count, 1);
        assert!(
            hit.colliding_symbols.iter().any(|s| s.contains("leaf"))
                && hit.colliding_symbols.iter().any(|s| s.contains("entry")),
            "expected colliding symbol names to include leaf and entry, got {:?}",
            hit.colliding_symbols
        );
        assert_eq!(hit.edge_paths.len(), 1);
        assert_eq!(hit.edge_paths[0].hop_count, 2);

        // Preflight check for candidate touching `entry` against `[wt_leaf]` must also report the 2-hop hit.
        let preflight = preflight_lane_change_multihop(
            wt_entry.to_str().unwrap(),
            Some("lane/entry"),
            &scan_entry.dirty_nodes,
            &overlays[..1],
            &csr,
            &sym_table,
            &MultiHopConfig::default(),
            None,
        )
        .expect("preflight multihop");
        assert_eq!(preflight.len(), 1);
        assert_eq!(preflight[0].min_hop_distance, 2);
    });
}

#[test]
fn devmap_mcp_ast_helpers_degrade_gracefully_without_binary() {
    with_env_enabled(|| {
        let (_dir, canon) = seed_multihop_repo();
        // Even if `devmap` binary is absent on PATH, bounded MCP helpers return Ok(available=false)
        // or Ok(available=true) without panicking or mutating the repo.
        let r1 = call_devmap_semantic_conflicts(
            &canon,
            &["main".to_string()],
            Some("main"),
            Duration::from_millis(100),
        )
        .expect("semantic_conflicts bounded call");
        assert_eq!(r1.tool_name, "devmap_semantic_conflicts");

        let r2 = call_devmap_diff_check(&canon, "HEAD", Some("HEAD"), Duration::from_millis(100))
            .expect("diff_check bounded call");
        assert_eq!(r2.tool_name, "devmap_diff_check");

        let r3 =
            call_devmap_breaking_check(&canon, "HEAD", Some("HEAD"), Duration::from_millis(100))
                .expect("breaking_check bounded call");
        assert_eq!(r3.tool_name, "devmap_breaking_check");

        // Verify empty CsrSymbolTable fallback formatting is deterministic.
        let empty = CsrSymbolTable::from_entries(BTreeMap::new());
        assert_eq!(empty.display_name(7), "csr_node:7");
        let mut custom = BTreeMap::new();
        custom.insert(
            7,
            SymbolMeta {
                qualified_name: "src/a.rs::foo".to_string(),
                name: "foo".to_string(),
                file_path: "src/a.rs".to_string(),
                kind: "Function".to_string(),
            },
        );
        let filled = CsrSymbolTable::from_entries(custom);
        assert_eq!(filled.display_name(7), "src/a.rs::foo");
        let _ = RoaringBitmap::new();
    });
}
