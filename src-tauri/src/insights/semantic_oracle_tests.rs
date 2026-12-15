//! Integration tests for the feature-gated hybrid blast-cone pre-filter and
//! quarantined build verification oracle (`research-semantic-collision`).

use crate::engine::git_cli::git_text;
use crate::engine::object_quarantine::MergeCandidate;
use crate::engine::worktree::{StatusRead, WorktreeInfo};
use crate::insights::merge_conflicts::{merge_conflicts_from_lanes, MAX_MERGE_PAIRS};
use crate::insights::semantic_oracle::test_hooks::{
    take_scratch_paths, with_budgets, with_custom_verifier, with_oracle_enabled,
};
use crate::insights::semantic_oracle::SemanticVerdict;
use crate::test_support::{git_in, git_repo, write};
use devmap_store::Store;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn snapshot_dir_bytes(dir: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(cur: &Path, root: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        let Ok(entries) = std::fs::read_dir(cur) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, root, out);
            } else if let Ok(bytes) = std::fs::read(&path) {
                let rel = path.strip_prefix(root).unwrap().display().to_string();
                out.push((rel, bytes));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

fn lane_info(root: &Path, name: &str, head: String) -> WorktreeInfo {
    WorktreeInfo {
        path: root
            .join(format!(".lanes/{name}"))
            .to_string_lossy()
            .into_owned(),
        name: name.into(),
        head,
        branch: Some(name.into()),
        is_bare: false,
        is_detached: false,
        is_main: false,
        is_locked: false,
        is_prunable: false,
        dirty_files: Some(0),
        diff_stat: None,
        main_divergence: None,
        active_routes: Vec::new(),
        scan_note: None,
        status_read: StatusRead::NotRead,
    }
}

fn make_branch(root: &Path, base_oid: &str, name: &str, file: &str, content: &str) -> WorktreeInfo {
    git_in(root, &["checkout", "-q", "-b", name, base_oid]);
    write(root, file, content);
    git_in(root, &["add", file]);
    git_in(root, &["commit", "-q", "-m", name]);
    let head = git_text(root, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    git_in(root, &["checkout", "-q", "main"]);
    lane_info(root, name, head)
}

/// Seeds a minimal pure-Rust crate with zero external dependencies and a real
/// DevMap SQLite graph recording `src/caller.rs::run -> src/math.rs::compute`,
/// while `src/unrelated.rs::standalone` has no edges to either file.
fn setup_rust_repo_with_devmap(
    indexed_head_override: Option<&str>,
) -> (tempfile::TempDir, PathBuf, String) {
    let dir = git_repo();
    let root = dir.path().canonicalize().unwrap();

    let cargo_toml =
        "[package]\nname = \"oracle_fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
    let lib_rs = "pub mod math;\npub mod caller;\npub mod unrelated;\n";
    let math_rs = "pub fn compute(x: i32) -> i32 {\n    x + 1\n}\n";
    let caller_rs = "use crate::math::compute;\npub fn run() -> i32 {\n    compute(1)\n}\n";
    let unrelated_rs = "pub fn standalone() -> i32 {\n    7\n}\n";

    write(&root, "Cargo.toml", cargo_toml);
    write(&root, "src/lib.rs", lib_rs);
    write(&root, "src/math.rs", math_rs);
    write(&root, "src/caller.rs", caller_rs);
    write(&root, "src/unrelated.rs", unrelated_rs);
    git_in(&root, &["add", "."]);
    git_in(&root, &["commit", "-q", "-m", "initial rust crate"]);
    let base_oid = git_text(&root, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();

    let db_path = devmap_query::paths::store_path(&root);
    std::fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    let store = Store::open(&db_path).expect("open fixture store");
    store.bind_repo_root(&root).unwrap();
    drop(store);

    let indexed_head = indexed_head_override.unwrap_or(&base_oid);
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let files: [(&str, &str, &str, &str); 3] = [
        ("src/math.rs", "compute", "src/math.rs::compute", math_rs),
        ("src/caller.rs", "run", "src/caller.rs::run", caller_rs),
        (
            "src/unrelated.rs",
            "standalone",
            "src/unrelated.rs::standalone",
            unrelated_rs,
        ),
    ];
    for (id, (path, _, _, _)) in (1i64..).zip(files) {
        conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, path))
            .unwrap();
    }
    let analysis = r#"{"total_files":3,"total_symbols":3,"total_edges":1,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#;
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 0.0, ?1, ?2, ?3)",
        (indexed_head, analysis, root.to_string_lossy().as_ref()),
    )
    .unwrap();
    let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity("rust");
    crate::test_support::stamp_current_resolver_epoch(&conn);
    for (id, (path, sym, qname, src)) in (1i64..).zip(files) {
        let content_hash = devmap_extract::source_identity(src) as i64;
        let span_end = src.len() as i64;
        let engine_json = serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
            grammar: "rust".to_string(),
            grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
        })
        .unwrap();
        let extraction_json = serde_json::json!({
            "file_path": path,
            "language": "rust",
            "content_hash": content_hash as u64,
            "parse_outcome": "Clean",
            "symbols": [{
                "name": sym,
                "qualified_name": qname,
                "kind": "Function",
                "span": { "start_byte": 0, "end_byte": span_end as usize },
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
                content_hash,
                &engine_json,
                &extraction_json,
                &grammar_ver,
                &analyzer_ver,
            ),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
             VALUES (?1, ?1, 1, NULL)",
            [id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO payload_nodes
               (payload_id, ord_in_file, name, qualified_name, kind,
                span_start, span_end, is_exported)
             VALUES (?1, 0, ?2, ?3, 'Function', 0, ?4, 1)",
            (id, sym, qname, span_end),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
             VALUES (?1, ?2, ?3, ?4)",
            (id << 24, sym, qname, path),
        )
        .unwrap();
    }
    // src/caller.rs::run calls src/math.rs::compute
    conn.execute(
        "INSERT INTO edge_rows
           (edge_id, source_file_id, target_file_id,
            source_symbol, target_symbol, edge_kind, confidence,
            valid_from, valid_to)
         VALUES (0, 2, 1, 'src/caller.rs::run', 'src/math.rs::compute', 'Calls', 0.95, 1, NULL)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO build_history
           (generation_id, built_at, head_sha, files, symbols, edges,
            dead_confident, dead_ambiguous, parse_failed, languages_covered,
            build_ms, db_bytes)
         VALUES (1, 0.0, ?1, 3, 3, 1, 0, 0, 0, 1, NULL, 0)",
        [indexed_head],
    )
    .unwrap();
    drop(conn);

    (dir, root, base_oid)
}

#[test]
fn blast_cone_prefilter_skips_unrelated_pairs_and_confirms_cross_file_build_breakage() {
    let (_dir, root, base_oid) = setup_rust_repo_with_devmap(None);

    // Lane A changes compute(x) -> compute(x, y) in src/math.rs.
    let lane_api = make_branch(
        &root,
        &base_oid,
        "lane-api",
        "src/math.rs",
        "pub fn compute(x: i32, y: i32) -> i32 {\n    x + y\n}\n",
    );
    // Lane B adds another 1-arg call to compute(2) in src/caller.rs.
    let lane_caller = make_branch(
        &root,
        &base_oid,
        "lane-caller",
        "src/caller.rs",
        "use crate::math::compute;\npub fn run() -> i32 {\n    compute(1) + compute(2)\n}\n",
    );
    // Lane C edits completely unrelated src/unrelated.rs.
    let lane_unrelated = make_branch(
        &root,
        &base_oid,
        "lane-unrelated",
        "src/unrelated.rs",
        "pub fn standalone() -> i32 {\n    42\n}\n",
    );

    let objects_before = snapshot_dir_bytes(&root.join(".git/objects"));
    let index_before = std::fs::read(root.join(".git/index")).unwrap();
    let _ = take_scratch_paths();

    let refs = [&lane_api, &lane_caller, &lane_unrelated];
    let report = with_oracle_enabled(true, || {
        merge_conflicts_from_lanes(&root, &refs, None, MAX_MERGE_PAIRS, Duration::from_secs(30))
    });

    assert!(report.ok, "{report:?}");
    assert_eq!(report.clean, 3, "all three pairs merge cleanly textually");
    assert_eq!(report.conflict, 0);

    // 1. Overlapping blast-cone pair (lane-api, lane-caller) must be confirmed as a build conflict.
    let breaking = report
        .items
        .iter()
        .find(|p| {
            (p.a_path == lane_api.path && p.b_path == lane_caller.path)
                || (p.a_path == lane_caller.path && p.b_path == lane_api.path)
        })
        .expect("api+caller pair");
    assert!(matches!(breaking.verdict, MergeCandidate::Clean { .. }));
    match &breaking.semantic {
        Some(SemanticVerdict::ConfirmedConflict {
            command,
            diagnostics,
            blast_overlap_files,
        }) => {
            assert!(command.contains("cargo check --offline"), "{command}");
            assert!(
                diagnostics.contains("E0061") || diagnostics.contains("argument"),
                "expected rustc arity error diagnostics, got: {diagnostics}"
            );
            assert!(
                blast_overlap_files.iter().any(|f| f == "src/caller.rs"),
                "expected src/caller.rs in blast overlap: {blast_overlap_files:?}"
            );
        }
        other => panic!("expected ConfirmedConflict for api+caller, got {other:?}"),
    }

    // 2. Unrelated disjoint pairs must be pruned by blast cone without running the compiler.
    for other_lane in [&lane_api, &lane_caller] {
        let pair = report
            .items
            .iter()
            .find(|p| {
                (p.a_path == other_lane.path && p.b_path == lane_unrelated.path)
                    || (p.a_path == lane_unrelated.path && p.b_path == other_lane.path)
            })
            .expect("unrelated pair");
        assert_eq!(
            pair.semantic,
            Some(SemanticVerdict::VerifiedClean {
                pruned_by_blast_cone: true,
                command: None,
            }),
            "expected blast-cone pruning for unrelated pair: {pair:?}"
        );
    }

    // 3. Only ONE scratch tree was materialized (for api+caller) and it was cleaned up on drop.
    let scratches = take_scratch_paths();
    assert_eq!(
        scratches.len(),
        1,
        "expected exactly 1 compiler materialization (2 pruned), got {scratches:?}"
    );
    for scratch in scratches {
        assert!(
            !scratch.exists(),
            "scratch directory {} survived drop",
            scratch.display()
        );
    }

    // 4. Repository .git/objects and .git/index are completely untouched.
    assert_eq!(
        snapshot_dir_bytes(&root.join(".git/objects")),
        objects_before,
        ".git/objects mutated"
    );
    assert_eq!(
        std::fs::read(root.join(".git/index")).unwrap(),
        index_before,
        ".git/index mutated"
    );
}

#[test]
fn compatible_overlapping_blast_cone_verifies_clean_and_cleans_up_scratch() {
    let (_dir, root, base_oid) = setup_rust_repo_with_devmap(None);

    let lane_api = make_branch(
        &root,
        &base_oid,
        "lane-api-ok",
        "src/math.rs",
        "pub fn compute(x: i32) -> i32 {\n    x + 10\n}\n",
    );
    let lane_caller = make_branch(
        &root,
        &base_oid,
        "lane-caller-ok",
        "src/caller.rs",
        "use crate::math::compute;\npub fn run() -> i32 {\n    compute(5)\n}\n",
    );

    let _ = take_scratch_paths();
    let refs = [&lane_api, &lane_caller];
    let report = with_oracle_enabled(true, || {
        merge_conflicts_from_lanes(&root, &refs, None, MAX_MERGE_PAIRS, Duration::from_secs(30))
    });

    assert_eq!(report.items.len(), 1);
    assert_eq!(
        report.items[0].semantic,
        Some(SemanticVerdict::VerifiedClean {
            pruned_by_blast_cone: false,
            command: Some("cargo check --offline --message-format=short".into()),
        }),
        "{:?}",
        report.items[0]
    );
    let scratches = take_scratch_paths();
    assert_eq!(scratches.len(), 1);
    assert!(
        !scratches[0].exists(),
        "scratch tree must be deleted on drop"
    );
}

#[test]
fn timeout_and_stale_devmap_and_cap_surface_as_unknown_never_clean() {
    let (_dir, root, base_oid) = setup_rust_repo_with_devmap(None);
    let lane_api = make_branch(
        &root,
        &base_oid,
        "lane-api-t",
        "src/math.rs",
        "pub fn compute(x: i32) -> i32 {\n    x + 2\n}\n",
    );
    let lane_caller = make_branch(
        &root,
        &base_oid,
        "lane-caller-t",
        "src/caller.rs",
        "use crate::math::compute;\npub fn run() -> i32 {\n    compute(3)\n}\n",
    );
    let refs = [&lane_api, &lane_caller];

    // 1. Zero semantic pair budget -> Unknown (never VerifiedClean).
    let timeout_report = with_oracle_enabled(true, || {
        with_budgets(
            Some(Duration::from_secs(30)),
            Some(Duration::ZERO),
            Some(4),
            || {
                merge_conflicts_from_lanes(
                    &root,
                    &refs,
                    None,
                    MAX_MERGE_PAIRS,
                    Duration::from_secs(30),
                )
            },
        )
    });
    assert!(
        matches!(
            &timeout_report.items[0].semantic,
            Some(SemanticVerdict::Unknown { reason }) if reason.contains("deadline") || reason.contains("budget")
        ),
        "expected Unknown on zero pair budget, got {:?}",
        timeout_report.items[0].semantic
    );

    // 2. Build check cap = 0 -> Unknown.
    let cap_report = with_oracle_enabled(true, || {
        with_budgets(None, None, Some(0), || {
            merge_conflicts_from_lanes(&root, &refs, None, MAX_MERGE_PAIRS, Duration::from_secs(30))
        })
    });
    assert!(
        matches!(
            &cap_report.items[0].semantic,
            Some(SemanticVerdict::Unknown { reason }) if reason.contains("cap (0)")
        ),
        "expected Unknown when build cap is 0, got {:?}",
        cap_report.items[0].semantic
    );

    // 3. Disabled runtime env flag -> semantic is None and zero scratch trees are created.
    let _ = take_scratch_paths();
    let disabled_report = with_oracle_enabled(false, || {
        merge_conflicts_from_lanes(&root, &refs, None, MAX_MERGE_PAIRS, Duration::from_secs(30))
    });
    assert_eq!(disabled_report.items[0].semantic, None);
    assert!(take_scratch_paths().is_empty());

    // 4. Stale DevMap index -> Unknown (never VerifiedClean).
    let (_stale_dir, stale_root, stale_base) =
        setup_rust_repo_with_devmap(Some("0000000000000000000000000000000000000000"));
    let s_api = make_branch(
        &stale_root,
        &stale_base,
        "stale-api",
        "src/math.rs",
        "pub fn compute(x: i32) -> i32 {\n    x + 9\n}\n",
    );
    let s_caller = make_branch(
        &stale_root,
        &stale_base,
        "stale-caller",
        "src/caller.rs",
        "use crate::math::compute;\npub fn run() -> i32 {\n    compute(9)\n}\n",
    );
    let stale_refs = [&s_api, &s_caller];
    let stale_report = with_oracle_enabled(true, || {
        merge_conflicts_from_lanes(
            &stale_root,
            &stale_refs,
            None,
            MAX_MERGE_PAIRS,
            Duration::from_secs(30),
        )
    });
    assert!(
        matches!(
            &stale_report.items[0].semantic,
            Some(SemanticVerdict::Unknown { reason }) if reason.contains("stale DevMap index")
        ),
        "expected Unknown on stale DevMap index, got {:?}",
        stale_report.items[0].semantic
    );

    // 5. Custom verifier simulating timeout error -> Unknown and scratch tree still cleaned up.
    let _ = take_scratch_paths();
    let custom_timeout = with_oracle_enabled(true, || {
        with_custom_verifier(
            |_scratch, _overlap, _rem| SemanticVerdict::Unknown {
                reason: "compiler check timed out".into(),
            },
            || {
                merge_conflicts_from_lanes(
                    &root,
                    &refs,
                    None,
                    MAX_MERGE_PAIRS,
                    Duration::from_secs(30),
                )
            },
        )
    });
    assert!(matches!(
        &custom_timeout.items[0].semantic,
        Some(SemanticVerdict::Unknown { reason }) if reason.contains("timed out")
    ));
    for scratch in take_scratch_paths() {
        assert!(!scratch.exists(), "scratch dir survived timeout");
    }
}
