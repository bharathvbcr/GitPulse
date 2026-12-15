//! Integration tests for the feature-gated, read-only DevMap 1-hop blast-cone
//! pre-filter (`research-semantic-collision`).

use crate::engine::git_cli::git_text;
use crate::engine::object_quarantine::MergeCandidate;
use crate::engine::worktree::{StatusRead, WorktreeInfo};
use crate::insights::merge_conflicts::{merge_conflicts_from_lanes, MAX_MERGE_PAIRS};
use crate::insights::semantic_oracle::test_hooks::{with_budgets, with_oracle_enabled};
use crate::insights::semantic_oracle::SemanticVerdict;
use crate::test_support::{git_in, git_repo, write};
use devmap_store::Store;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

fn snapshot_dir_bytes(dir: &Path) -> io::Result<Vec<(String, Vec<u8>)>> {
    fn walk(cur: &Path, root: &Path, out: &mut Vec<(String, Vec<u8>)>) -> io::Result<()> {
        for entry in std::fs::read_dir(cur)? {
            let entry = entry?;
            let path = entry.path();
            let file_type = entry.file_type()?;
            if file_type.is_symlink() {
                let target = std::fs::read_link(&path)?;
                let rel = path
                    .strip_prefix(root)
                    .map_err(io::Error::other)?
                    .display()
                    .to_string();
                out.push((
                    format!("symlink:{rel}"),
                    target.to_string_lossy().as_bytes().to_vec(),
                ));
            } else if file_type.is_dir() {
                walk(&path, root, out)?;
            } else if file_type.is_file() {
                let bytes = std::fs::read(&path)?;
                let rel = path
                    .strip_prefix(root)
                    .map_err(io::Error::other)?
                    .display()
                    .to_string();
                out.push((rel, bytes));
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out)?;
    out.sort();
    Ok(out)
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

/// Seeds a minimal pure-Rust crate with a real DevMap SQLite graph recording
/// `src/caller.rs::run -> src/math.rs::compute`, while
/// `src/unrelated.rs::standalone` has no edges to either file.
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
fn blast_cone_prefilter_prunes_unrelated_pairs_and_flags_overlapping_cones_read_only() {
    let (_dir, root, base_oid) = setup_rust_repo_with_devmap(None);

    let lane_api = make_branch(
        &root,
        &base_oid,
        "lane-api",
        "src/math.rs",
        "pub fn compute(x: i32, y: i32) -> i32 {\n    x + y\n}\n",
    );
    let lane_caller = make_branch(
        &root,
        &base_oid,
        "lane-caller",
        "src/caller.rs",
        "use crate::math::compute;\npub fn run() -> i32 {\n    compute(42)\n}\n",
    );
    let lane_unrelated = make_branch(
        &root,
        &base_oid,
        "lane-unrelated",
        "src/unrelated.rs",
        "pub fn standalone() -> i32 {\n    99\n}\n",
    );

    let objects_before = snapshot_dir_bytes(&root.join(".git/objects")).unwrap();
    let index_before = std::fs::read(root.join(".git/index")).unwrap();

    // Runtime gate OFF: semantic field must stay None.
    let disabled = with_oracle_enabled(false, || {
        merge_conflicts_from_lanes(
            &root,
            &[&lane_api, &lane_caller, &lane_unrelated],
            None,
            MAX_MERGE_PAIRS,
            Duration::from_secs(20),
        )
    });
    assert!(disabled.ok);
    assert_eq!(disabled.clean, 3);
    assert!(disabled.items.iter().all(|item| item.semantic.is_none()));

    // Runtime gate ON: read-only blast-cone pre-filter runs without spawning compilers.
    let enabled = with_oracle_enabled(true, || {
        merge_conflicts_from_lanes(
            &root,
            &[&lane_api, &lane_caller, &lane_unrelated],
            None,
            MAX_MERGE_PAIRS,
            Duration::from_secs(20),
        )
    });
    assert!(enabled.ok);
    assert_eq!(enabled.clean, 3);

    let find_pair = |a: &WorktreeInfo, b: &WorktreeInfo| {
        enabled
            .items
            .iter()
            .find(|item| {
                (item.a_head == a.head && item.b_head == b.head)
                    || (item.a_head == b.head && item.b_head == a.head)
            })
            .expect("pair present")
    };

    // (lane_api, lane_caller): overlapping 1-hop blast cones -> SuspectedOverlap.
    let api_caller = find_pair(&lane_api, &lane_caller);
    assert!(matches!(api_caller.verdict, MergeCandidate::Clean { .. }));
    match &api_caller.semantic {
        Some(SemanticVerdict::SuspectedOverlap {
            blast_overlap_files,
        }) => {
            assert!(
                blast_overlap_files.iter().any(|p| p == "src/caller.rs"),
                "expected src/caller.rs in blast overlap, got {blast_overlap_files:?}"
            );
        }
        other => panic!("expected SuspectedOverlap for api+caller, got {other:?}"),
    }

    // Unrelated pairs are pruned by disjoint 1-hop blast cones -> VerifiedClean.
    for (name, pair) in [
        ("api+unrelated", find_pair(&lane_api, &lane_unrelated)),
        ("caller+unrelated", find_pair(&lane_caller, &lane_unrelated)),
    ] {
        assert!(
            matches!(
                &pair.semantic,
                Some(SemanticVerdict::VerifiedClean {
                    pruned_by_blast_cone: true,
                })
            ),
            "expected blast-cone pruning for {name}, got {:?}",
            pair.semantic
        );
    }

    // Repository .git/objects and .git/index must remain byte-for-byte identical.
    let objects_after = snapshot_dir_bytes(&root.join(".git/objects")).unwrap();
    let index_after = std::fs::read(root.join(".git/index")).unwrap();
    assert_eq!(
        objects_before, objects_after,
        ".git/objects must not be mutated"
    );
    assert_eq!(index_before, index_after, ".git/index must not be mutated");
}

#[test]
fn pairwise_merge_base_evaluates_lanes_even_when_main_has_same_change_as_lane_a() {
    let (_dir, root, base_oid) = setup_rust_repo_with_devmap(None);

    // Fork lane A and lane B from base_oid.
    let lane_a = make_branch(
        &root,
        &base_oid,
        "lane-a",
        "src/math.rs",
        "pub fn compute(x: i32, y: i32) -> i32 {\n    x + y\n}\n",
    );
    let lane_b = make_branch(
        &root,
        &base_oid,
        "lane-b",
        "src/caller.rs",
        "use crate::math::compute;\npub fn run() -> i32 {\n    compute(7)\n}\n",
    );

    // Advance main with the exact same change as lane A so diff-tree(main, lane_a) is empty,
    // while merge-base(lane_a, lane_b) is still base_oid (which matches the DevMap index).
    write(
        &root,
        "src/math.rs",
        "pub fn compute(x: i32, y: i32) -> i32 {\n    x + y\n}\n",
    );
    git_in(&root, &["add", "src/math.rs"]);
    git_in(&root, &["commit", "-q", "-m", "main mirrors lane-a"]);

    let report = with_oracle_enabled(true, || {
        merge_conflicts_from_lanes(
            &root,
            &[&lane_a, &lane_b],
            None,
            MAX_MERGE_PAIRS,
            Duration::from_secs(20),
        )
    });
    assert!(report.ok);
    assert_eq!(report.clean, 1);
    assert!(
        matches!(
            &report.items[0].semantic,
            Some(SemanticVerdict::SuspectedOverlap { blast_overlap_files })
                if blast_overlap_files.iter().any(|p| p == "src/caller.rs")
        ),
        "expected pairwise merge-base evaluation to detect overlap despite main matching lane A, got {:?}",
        report.items[0].semantic
    );
}

#[test]
fn stale_devmap_and_exhausted_budget_surface_unknown_without_affecting_textual_verdict() {
    // 1. Stale DevMap index (mismatched with pair's merge base) -> Unknown.
    let stale_oid = "0".repeat(40);
    let (_dir_stale, root_stale, base_stale) = setup_rust_repo_with_devmap(Some(&stale_oid));
    let a = make_branch(
        &root_stale,
        &base_stale,
        "stale-a",
        "src/math.rs",
        "pub fn compute(x: i32) -> i32 {\n    x + 2\n}\n",
    );
    let b = make_branch(
        &root_stale,
        &base_stale,
        "stale-b",
        "src/unrelated.rs",
        "pub fn standalone() -> i32 {\n    8\n}\n",
    );
    let stale_res = with_oracle_enabled(true, || {
        merge_conflicts_from_lanes(
            &root_stale,
            &[&a, &b],
            None,
            MAX_MERGE_PAIRS,
            Duration::from_secs(20),
        )
    });
    assert!(stale_res.ok);
    assert_eq!(stale_res.clean, 1);
    assert!(
        matches!(
            &stale_res.items[0].semantic,
            Some(SemanticVerdict::Unknown { reason }) if reason.contains("stale DevMap index")
        ),
        "expected Unknown for stale DevMap index, got {:?}",
        stale_res.items[0].semantic
    );

    // 2. Zero semantic budget -> textual merge still succeeds (Clean), semantic is Unknown.
    let (_dir, root, base_oid) = setup_rust_repo_with_devmap(None);
    let x = make_branch(
        &root,
        &base_oid,
        "budget-a",
        "src/math.rs",
        "pub fn compute(x: i32) -> i32 {\n    x + 3\n}\n",
    );
    let y = make_branch(
        &root,
        &base_oid,
        "budget-b",
        "src/caller.rs",
        "use crate::math::compute;\npub fn run() -> i32 {\n    compute(2)\n}\n",
    );
    let budget_res = with_oracle_enabled(true, || {
        with_budgets(Some(Duration::ZERO), Some(Duration::ZERO), || {
            merge_conflicts_from_lanes(
                &root,
                &[&x, &y],
                None,
                MAX_MERGE_PAIRS,
                Duration::from_secs(20),
            )
        })
    });
    assert!(budget_res.ok);
    assert_eq!(budget_res.clean, 1);
    assert!(
        matches!(
            &budget_res.items[0].semantic,
            Some(SemanticVerdict::Unknown { reason }) if reason.contains("budget")
        ),
        "expected Unknown for zero semantic budget, got {:?}",
        budget_res.items[0].semantic
    );
}
