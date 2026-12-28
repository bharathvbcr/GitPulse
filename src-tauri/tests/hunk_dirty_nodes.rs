// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless-compatible integration test for hunk-scoped dirty-node attribution
//! in `codeintel::worktree_overlay::compute_worktree_dirty_nodes_readonly`.

mod common;

use rusqlite::Connection;
use std::fs;
use std::path::Path;
use std::process::Command;
use waylode_lib::codeintel::worktree_overlay::compute_worktree_dirty_nodes_readonly;
use waylode_lib::procguard::LockedSpawn;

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

#[test]
fn disjoint_hunk_edits_in_same_file_produce_zero_csr_overlap() {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().expect("tempdir");
    let anchor = dir.path();
    git(anchor, &["init", "-q", "-b", "main"]);
    git(anchor, &["config", "user.name", "Waylode Test"]);
    git(anchor, &["config", "user.email", "test@waylode.dev"]);
    fs::create_dir_all(anchor.join("src")).unwrap();

    let shared_src = concat!(
        "pub fn alpha() -> i32 {\n",
        "    1\n",
        "}\n",
        "\n",
        "pub fn beta() -> i32 {\n",
        "    2\n",
        "}\n",
    );
    let caller_src = "pub fn call_both() -> i32 { alpha() + beta() }\n";
    fs::write(anchor.join("src/shared.rs"), shared_src).unwrap();
    fs::write(anchor.join("src/caller.rs"), caller_src).unwrap();
    git(anchor, &["add", "."]);
    git(anchor, &["commit", "-q", "-m", "seed two-symbol file"]);

    let canon_anchor = fs::canonicalize(anchor).unwrap();
    let head_sha = git(&canon_anchor, &["rev-parse", "HEAD"]);
    common::trust_repo(&canon_anchor);
    waylode_lib::devmap::ensure_state_dir_excluded(&canon_anchor);

    let alpha_start = shared_src.find("pub fn alpha").unwrap() as i64;
    let alpha_end = (shared_src.find("pub fn beta").unwrap() - 1) as i64;
    let beta_start = shared_src.find("pub fn beta").unwrap() as i64;
    let beta_end = shared_src.len() as i64;

    let db = devmap_query::paths::store_path(&canon_anchor);
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let store = devmap_store::Store::open(&db).unwrap();
    store.bind_repo_root(&canon_anchor).unwrap();
    drop(store);

    let root_str = canon_anchor.to_string_lossy().into_owned();
    let conn = Connection::open(&db).unwrap();
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 0.0, ?1, ?2, ?3)",
        (
            &head_sha,
            r#"{"total_files":2,"total_symbols":3,"total_edges":2,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#,
            &root_str,
        ),
    )
    .unwrap();

    for (id, path) in [(1i64, "src/shared.rs"), (2i64, "src/caller.rs")] {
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
           (1, 0, 'alpha', 'src/shared.rs::alpha', 'Function', ?1, ?2, 1),
           (1, 1, 'beta', 'src/shared.rs::beta', 'Function', ?3, ?4, 1),
           (2, 0, 'call_both', 'src/caller.rs::call_both', 'Function', 0, ?5, 1)",
        (
            alpha_start,
            alpha_end,
            beta_start,
            beta_end,
            caller_src.len() as i64,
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
           (0, 2, 1, 'call_both', 'alpha', 'Calls', 0.95, 1, NULL),
           (1, 2, 1, 'call_both', 'beta', 'Calls', 0.95, 1, NULL)",
        [],
    )
    .unwrap();
    drop(conn);

    let _csr = waylode_lib::codeintel::open_repo_csr_graph(&root_str).unwrap();

    let wt_parent = tempfile::tempdir().unwrap();
    let wt_a = wt_parent.path().join("wt-alpha");
    let wt_b = wt_parent.path().join("wt-beta");
    git(
        &canon_anchor,
        &[
            "worktree",
            "add",
            "-b",
            "lane/alpha",
            wt_a.to_str().unwrap(),
        ],
    );
    git(
        &canon_anchor,
        &["worktree", "add", "-b", "lane/beta", wt_b.to_str().unwrap()],
    );
    common::trust_repo(&wt_a);
    common::trust_repo(&wt_b);

    // Worktree A edits ONLY alpha (line 2).
    let shared_a = shared_src.replace("    1\n", "    101\n");
    fs::write(wt_a.join("src/shared.rs"), shared_a).unwrap();

    // Worktree B edits ONLY beta (line 6).
    let shared_b = shared_src.replace("    2\n", "    202\n");
    fs::write(wt_b.join("src/shared.rs"), shared_b).unwrap();

    let scan_a = compute_worktree_dirty_nodes_readonly(wt_a.to_str().unwrap(), Some(&canon_anchor))
        .expect("scan wt_a");
    let scan_b = compute_worktree_dirty_nodes_readonly(wt_b.to_str().unwrap(), Some(&canon_anchor))
        .expect("scan wt_b");

    assert!(
        !scan_a.dirty_nodes.is_empty(),
        "wt_a must attribute alpha's CSR node"
    );
    assert!(
        !scan_b.dirty_nodes.is_empty(),
        "wt_b must attribute beta's CSR node"
    );
    let overlap: Vec<u32> = scan_a
        .dirty_nodes
        .to_vec()
        .into_iter()
        .filter(|nid| scan_b.dirty_nodes.contains(*nid))
        .collect();
    assert!(
        overlap.is_empty(),
        "disjoint hunk edits to alpha and beta in src/shared.rs must produce zero CSR overlap, got {overlap:?}"
    );
}
