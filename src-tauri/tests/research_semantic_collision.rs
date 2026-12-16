//! Integration tests for the feature-gated cross-file semantic collision
//! prototype (`waylode_lib::insights::semantic_collision`).
//!
//! Covers:
//! - Runtime opt-in gating (`WAYLODE_RESEARCH_SEMANTIC_COLLISION=1`)
//! - Shared downstream symbols at `k = 1` and `k = 2` via real `blast_report`
//!   and real `devmap_store::Store` SQLite fixtures
//! - Disjoint cones returning `Disjoint` with `complete == true`
//! - Stale DevMap index refusals returning `Inconclusive` (never silently clean)

use std::path::Path;
use std::sync::Mutex;
use waylode_lib::codeintel::devmap_db_path;
use waylode_lib::insights::semantic_collision::{
    analyze_worktree_pair, SemanticCollisionVerdict, RESEARCH_SEMANTIC_COLLISION_ENV,
};
use waylode_lib::procguard::LockedSpawn;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn git(cwd: &Path, args: &[&str]) -> String {
    let mut cmd = std::process::Command::new("git");
    cmd.args([
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "-c",
        "commit.gpgsign=false",
    ])
    .args(args)
    .current_dir(cwd);
    let out = cmd.output_locked().expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct FixtureFile<'a> {
    path: &'a str,
    sym: &'a str,
    qname: &'a str,
    src: &'a str,
}

struct FixtureEdge<'a> {
    src_file_id: i64,
    dst_file_id: i64,
    src_sym: &'a str,
    dst_sym: &'a str,
}

fn seed_devmap_store(
    repo: &Path,
    head_sha: &str,
    files: &[FixtureFile<'_>],
    edges: &[FixtureEdge<'_>],
) {
    let canon = repo.canonicalize().expect("canonicalize repo");
    let db_path = devmap_db_path(canon.to_str().unwrap());
    if let Some(parent) = db_path.parent() {
        std::fs::create_dir_all(parent).expect("create devmap parent dir");
    }
    let store = devmap_store::Store::open(&db_path).expect("open devmap store");
    store.bind_repo_root(&canon).expect("bind repo root");
    drop(store);

    let conn = rusqlite::Connection::open(&db_path).expect("open sqlite");
    for (idx, f) in files.iter().enumerate() {
        let id = (idx + 1) as i64;
        conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, f.path))
            .unwrap();
    }
    let analysis = serde_json::json!({
        "total_files": files.len(),
        "total_symbols": files.len(),
        "total_edges": edges.len(),
        "dead_symbols": [],
        "communities": [],
        "status": "Ok",
        "unresolved_calls": 0
    })
    .to_string();
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 0.0, ?1, ?2, ?3)",
        (head_sha, &analysis, canon.to_string_lossy().as_ref()),
    )
    .unwrap();
    conn.execute(
        "UPDATE generations SET analysis_json = json_set(analysis_json, '$.resolver_epoch', ?1)",
        [devmap_resolve::resolver::RESOLUTION_REUSE_EPOCH],
    )
    .unwrap();

    let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity("rust");
    for (idx, f) in files.iter().enumerate() {
        let id = (idx + 1) as i64;
        let content_hash = devmap_extract::source_identity(f.src) as i64;
        let span_end = f.src.len() as i64;
        let engine_json = serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
            grammar: "rust".to_string(),
            grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
        })
        .unwrap();
        let extraction_json = serde_json::json!({
            "file_path": f.path,
            "language": "rust",
            "content_hash": content_hash as u64,
            "parse_outcome": "Clean",
            "symbols": [{
                "name": f.sym,
                "qualified_name": f.qname,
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
            (id, f.sym, f.qname, span_end),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
             VALUES (?1, ?2, ?3, ?4)",
            (id << 24, f.sym, f.qname, f.path),
        )
        .unwrap();
    }
    for (idx, e) in edges.iter().enumerate() {
        conn.execute(
            "INSERT INTO edge_rows
               (edge_id, source_file_id, target_file_id,
                source_symbol, target_symbol, edge_kind, confidence,
                valid_from, valid_to)
             VALUES (?1, ?2, ?3, ?4, ?5, 'Calls', 0.95, 1, NULL)",
            (
                idx as i64,
                e.src_file_id,
                e.dst_file_id,
                e.src_sym,
                e.dst_sym,
            ),
        )
        .unwrap();
    }
    conn.execute(
        "INSERT INTO build_history
           (generation_id, built_at, head_sha, files, symbols, edges,
            dead_confident, dead_ambiguous, parse_failed, languages_covered,
            build_ms, db_bytes)
         VALUES (1, 0.0, ?1, ?2, ?2, ?3, 0, 0, 0, 1, NULL, 0)",
        (head_sha, files.len() as i64, edges.len() as i64),
    )
    .unwrap();
}

#[test]
fn env_gate_blocks_execution_when_unset() {
    let _guard = ENV_LOCK.lock().unwrap();
    std::env::remove_var(RESEARCH_SEMANTIC_COLLISION_ENV);
    let report = analyze_worktree_pair("/nonexistent-a", "/nonexistent-b", "HEAD", 1);
    assert_eq!(report.verdict, SemanticCollisionVerdict::Disabled);
    assert!(!report.complete);
    assert!(report
        .reason
        .as_deref()
        .is_some_and(|r| r.contains(RESEARCH_SEMANTIC_COLLISION_ENV)));
}

#[test]
fn end_to_end_worktree_pair_detects_shared_downstream_disjoint_and_stale_refusal() {
    let _guard = ENV_LOCK.lock().unwrap();
    std::env::set_var(RESEARCH_SEMANTIC_COLLISION_ENV, "1");

    let sandbox = tempfile::tempdir().expect("sandbox");
    let repo_a = sandbox.path().join("lane_a");
    let repo_b = sandbox.path().join("lane_b");
    std::fs::create_dir_all(repo_a.join("src")).unwrap();

    let a_v1 = "pub fn alpha(x: i32) -> i32 {\n    x + 1\n}\n";
    let b_v1 = "pub fn beta(x: i32) -> i32 {\n    x + 2\n}\n";
    let mid_src = "pub fn bridge(x: i32) -> i32 {\n    crate::a::alpha(x)\n}\n";
    let top_src =
        "pub fn coordinator(x: i32) -> i32 {\n    crate::mid::bridge(x) + crate::b::beta(x)\n}\n";
    let iso_src = "pub fn isolated(x: i32) -> i32 {\n    x * 2\n}\n";

    std::fs::write(repo_a.join("src/a.rs"), a_v1).unwrap();
    std::fs::write(repo_a.join("src/b.rs"), b_v1).unwrap();
    std::fs::write(repo_a.join("src/mid.rs"), mid_src).unwrap();
    std::fs::write(repo_a.join("src/top.rs"), top_src).unwrap();
    std::fs::write(repo_a.join("src/iso.rs"), iso_src).unwrap();

    git(&repo_a, &["init", "-q", "-b", "main"]);
    git(&repo_a, &["add", "."]);
    git(&repo_a, &["commit", "-q", "-m", "base"]);
    let base_sha = git(&repo_a, &["rev-parse", "HEAD"]);

    // Clone into lane_b so both repos share identical base commit history
    git(
        sandbox.path(),
        &[
            "clone",
            "-q",
            repo_a.to_str().unwrap(),
            repo_b.to_str().unwrap(),
        ],
    );

    // Lane A modifies src/a.rs (2 hops from coordinator via bridge)
    let a_v2 = "pub fn alpha(x: i32) -> i32 {\n    x + 10\n}\n";
    std::fs::write(repo_a.join("src/a.rs"), a_v2).unwrap();
    git(&repo_a, &["add", "src/a.rs"]);
    git(&repo_a, &["commit", "-q", "-m", "lane a edits alpha"]);
    let head_a = git(&repo_a, &["rev-parse", "HEAD"]);

    // Lane B modifies src/b.rs (1 hop from coordinator)
    let b_v2 = "pub fn beta(x: i32) -> i32 {\n    x + 20\n}\n";
    std::fs::write(repo_b.join("src/b.rs"), b_v2).unwrap();
    git(&repo_b, &["add", "src/b.rs"]);
    git(&repo_b, &["commit", "-q", "-m", "lane b edits beta"]);
    let head_b = git(&repo_b, &["rev-parse", "HEAD"]);

    let edges = [
        FixtureEdge {
            src_file_id: 3,
            dst_file_id: 1,
            src_sym: "src/mid.rs::bridge",
            dst_sym: "src/a.rs::alpha",
        },
        FixtureEdge {
            src_file_id: 4,
            dst_file_id: 3,
            src_sym: "src/top.rs::coordinator",
            dst_sym: "src/mid.rs::bridge",
        },
        FixtureEdge {
            src_file_id: 4,
            dst_file_id: 2,
            src_sym: "src/top.rs::coordinator",
            dst_sym: "src/b.rs::beta",
        },
    ];

    seed_devmap_store(
        &repo_a,
        &head_a,
        &[
            FixtureFile {
                path: "src/a.rs",
                sym: "alpha",
                qname: "src/a.rs::alpha",
                src: a_v2,
            },
            FixtureFile {
                path: "src/b.rs",
                sym: "beta",
                qname: "src/b.rs::beta",
                src: b_v1,
            },
            FixtureFile {
                path: "src/mid.rs",
                sym: "bridge",
                qname: "src/mid.rs::bridge",
                src: mid_src,
            },
            FixtureFile {
                path: "src/top.rs",
                sym: "coordinator",
                qname: "src/top.rs::coordinator",
                src: top_src,
            },
            FixtureFile {
                path: "src/iso.rs",
                sym: "isolated",
                qname: "src/iso.rs::isolated",
                src: iso_src,
            },
        ],
        &edges,
    );

    seed_devmap_store(
        &repo_b,
        &head_b,
        &[
            FixtureFile {
                path: "src/a.rs",
                sym: "alpha",
                qname: "src/a.rs::alpha",
                src: a_v1,
            },
            FixtureFile {
                path: "src/b.rs",
                sym: "beta",
                qname: "src/b.rs::beta",
                src: b_v2,
            },
            FixtureFile {
                path: "src/mid.rs",
                sym: "bridge",
                qname: "src/mid.rs::bridge",
                src: mid_src,
            },
            FixtureFile {
                path: "src/top.rs",
                sym: "coordinator",
                qname: "src/top.rs::coordinator",
                src: top_src,
            },
            FixtureFile {
                path: "src/iso.rs",
                sym: "isolated",
                qname: "src/iso.rs::isolated",
                src: iso_src,
            },
        ],
        &edges,
    );

    let a_str = repo_a.to_str().unwrap();
    let b_str = repo_b.to_str().unwrap();

    // At k = 1, alpha reaches bridge (1 hop) and beta reaches coordinator (1 hop) -> Disjoint!
    let k1 = analyze_worktree_pair(a_str, b_str, &base_sha, 1);
    assert_eq!(k1.verdict, SemanticCollisionVerdict::Disjoint, "{k1:?}");
    assert!(k1.complete, "{k1:?}");
    assert!(k1.shared_symbols.is_empty());

    // At k = 2, alpha reaches coordinator (2 hops) and beta reaches coordinator (1 hop) -> Overlap!
    let k2 = analyze_worktree_pair(a_str, b_str, &base_sha, 2);
    assert_eq!(k2.verdict, SemanticCollisionVerdict::Overlap, "{k2:?}");
    assert!(k2.complete, "{k2:?}");
    assert!(
        k2.shared_symbols.iter().any(|s| {
            s.qualified_name == "src/top.rs::coordinator"
                && s.left_distance == 2
                && s.right_distance == 1
        }),
        "expected coordinator at (2, 1), got {:?}",
        k2.shared_symbols
    );
    assert!(k2.shared_files.iter().any(|f| f.path == "src/top.rs"
        && f.left_nearest_distance == 2
        && f.right_nearest_distance == 1));

    // Advance lane_b HEAD without updating its DevMap index -> stale index refusal!
    let iso_v2 = "pub fn isolated(x: i32) -> i32 {\n    x * 3\n}\n";
    std::fs::write(repo_b.join("src/iso.rs"), iso_v2).unwrap();
    git(&repo_b, &["add", "src/iso.rs"]);
    git(&repo_b, &["commit", "-q", "-m", "advance head past index"]);

    let stale = analyze_worktree_pair(a_str, b_str, &base_sha, 1);
    assert_eq!(
        stale.verdict,
        SemanticCollisionVerdict::Inconclusive,
        "{stale:?}"
    );
    assert!(!stale.complete);
    assert!(
        stale
            .right
            .refusals
            .iter()
            .any(|r| r.contains("stale DevMap index")),
        "expected stale DevMap index refusal, got {:?}",
        stale.right.refusals
    );

    std::env::remove_var(RESEARCH_SEMANTIC_COLLISION_ENV);
}
