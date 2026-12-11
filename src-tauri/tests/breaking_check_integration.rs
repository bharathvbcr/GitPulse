mod common;

use dc_breaking_check::BreakingVerdict;
use devmap_store::Store;
use std::fs;
use std::path::Path;
use waylode_lib::codeintel::breaking::{
    check_breaking_range, enforce_breaking_gate, preview_many_in_process,
};
use waylode_lib::codeintel::devmap_db_path;
use waylode_lib::engine::git_cli::git_text;

fn init_indexed_repo() -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .arg(root)
        .status()
        .unwrap();
    assert!(status.success());
    let repo_str = root.to_string_lossy().to_string();
    let inspected = waylode_lib::repository_trust::inspect(&repo_str).unwrap();
    waylode_lib::repository_trust::grant(&repo_str, &inspected.identity, false).unwrap();
    git_text(root, &["config", "user.name", "Waylode Test"]).unwrap();
    git_text(root, &["config", "user.email", "test@waylode.local"]).unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(
        root.join("src/api.rs"),
        "pub fn greet(name: &str) -> String {\n    name.to_string()\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("src/caller.rs"),
        "pub fn run() -> String {\n    greet(\"hi\")\n}\n",
    )
    .unwrap();
    git_text(root, &["add", "."]).unwrap();
    git_text(root, &["commit", "-q", "-m", "base"]).unwrap();
    let base_sha = git_text(root, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();

    let repo_str = root.to_string_lossy().to_string();
    let db_path = devmap_db_path(&repo_str);
    fs::create_dir_all(db_path.parent().unwrap()).unwrap();
    {
        let store = Store::open(&db_path).unwrap();
        store.bind_repo_root(root).unwrap();
    }
    let conn = rusqlite::Connection::open(&db_path).unwrap();
    let analysis_json = r#"{"total_files":2,"total_symbols":2,"total_edges":1,"status":"Ok","hotspots":[],"cycles":[],"dead_symbols":[],"communities":[],"file_metrics":{},"languages":{}}"#;
    conn.execute(
        "INSERT INTO generations (created_at, head_sha, analysis_json)
         VALUES (1.0, ?1, ?2)",
        rusqlite::params![base_sha, analysis_json],
    )
    .unwrap();
    let gen_id: i64 = conn.last_insert_rowid();
    conn.execute(
        "INSERT OR IGNORE INTO paths (path) VALUES (?1)",
        ["src/caller.rs"],
    )
    .unwrap();
    conn.execute(
        "INSERT OR IGNORE INTO paths (path) VALUES (?1)",
        ["src/api.rs"],
    )
    .unwrap();
    let sf_id: i64 = conn
        .query_row(
            "SELECT id FROM paths WHERE path = 'src/caller.rs'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let tf_id: i64 = conn
        .query_row("SELECT id FROM paths WHERE path = 'src/api.rs'", [], |r| {
            r.get(0)
        })
        .unwrap();
    conn.execute(
        "INSERT INTO edge_rows
            (source_file_id, target_file_id, source_symbol, target_symbol,
             edge_kind, confidence, resolution, candidate_total, valid_from, valid_to)
         VALUES (?1, ?2, 'src/caller.rs::run', 'src/api.rs::greet', 'Calls', 1.0, NULL, 1, ?3, NULL)",
        rusqlite::params![sf_id, tf_id, gen_id],
    )
    .unwrap();
    drop(conn);
    (dir, base_sha)
}

#[test]
fn in_process_preview_many_evaluates_beyond_16_files_without_subprocesses() {
    let (dir, _base) = init_indexed_repo();
    let repo_str = dir.path().to_string_lossy().to_string();
    let buffers: Vec<(String, String)> = (0..22)
        .map(|i| {
            (
                format!("src/mod_{i:02}.rs"),
                format!("pub fn f_{i}() -> i32 {{ {i} }}\n"),
            )
        })
        .collect();
    let out = preview_many_in_process(&repo_str, &buffers, || false)
        .expect("indexed store should run in-process");
    assert!(out.available);
    assert!(out.binary.is_none());
    assert!(!out.truncated);
    assert_eq!(out.files_total, 22);
    assert_eq!(out.files_omitted, 0);
    assert_eq!(out.files.len(), 22);
}

#[test]
fn in_process_range_check_caches_and_enforces_human_override() {
    let (dir, base_sha) = init_indexed_repo();
    let root = dir.path();
    fs::write(
        root.join("src/api.rs"),
        "pub fn greet(name: &str, loud: bool) -> String {\n    if loud { name.to_uppercase() } else { name.to_string() }\n}\n",
    )
    .unwrap();
    git_text(root, &["add", "src/api.rs"]).unwrap();
    git_text(root, &["commit", "-q", "-m", "breaking signature"]).unwrap();
    let head_sha = git_text(root, &["rev-parse", "HEAD"])
        .unwrap()
        .trim()
        .to_string();
    let repo_str = root.to_string_lossy().to_string();

    let first = check_breaking_range(&repo_str, &base_sha, &head_sha, None);
    assert_eq!(
        first.verdict,
        BreakingVerdict::Blocking,
        "expected Blocking, got {:?}, degraded={:?}",
        first.verdict,
        first.degraded
    );
    assert!(!first.cache_stats.range_cache_hit);
    assert!(first.broken_callers_count >= 1);

    let second = check_breaking_range(&repo_str, &base_sha, &head_sha, None);
    assert_eq!(second.verdict, BreakingVerdict::Blocking);
    assert!(second.cache_stats.range_cache_hit);

    assert!(enforce_breaking_gate(&repo_str, &base_sha, &head_sha, false).is_err());
    assert!(enforce_breaking_gate(&repo_str, &base_sha, &head_sha, true).is_ok());
    assert!(
        waylode_lib::github::pr_worktree::verify_pr_worktree_breaking(
            Path::new(&repo_str),
            &base_sha,
            &head_sha,
            false
        )
        .is_err()
    );
    assert!(
        waylode_lib::github::pr_worktree::verify_pr_worktree_breaking(
            Path::new(&repo_str),
            &base_sha,
            &head_sha,
            true
        )
        .is_ok()
    );
}
