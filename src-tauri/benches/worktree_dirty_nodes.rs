//! Multi-file dirty-node and overlay-sync benchmark across 100, 500, and 2,000
//! dirty files, recording wall-clock latency and SQLite statement counts.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --no-default-features --bench worktree_dirty_nodes`
//! (`-- --smoke` for 3 samples).

mod common;

use common::fixture::{git, trust_repo};
use common::{interleave, Case, Report, Sample};
use std::path::{Path, PathBuf};
use std::time::Instant;

const TOTAL_INDEXED_FILES: usize = 2_000;
const DIRTY_COUNTS: [usize; 3] = [100, 500, 2_000];

fn text(path: &Path) -> &str {
    path.to_str().expect("fixture path is UTF-8")
}

/// Builds a Git repository with `TOTAL_INDEXED_FILES` Rust source files, a
/// populated DevMap SQLite store, and a materialized CSR sidecar, then creates
/// three clean worktrees dirtied with 100, 500, and 2,000 modified files.
fn build_fixture(root: &Path) -> Vec<(usize, PathBuf)> {
    let anchor = root.join("anchor");
    std::fs::create_dir_all(anchor.join("src")).expect("mkdir src");
    git(&anchor, &["init", "-q", "-b", "main"]);

    let mut file_specs: Vec<(String, String, i64)> = Vec::with_capacity(TOTAL_INDEXED_FILES);
    for i in 0..TOTAL_INDEXED_FILES {
        let rel = format!("src/mod_{i:04}.rs");
        let sym = format!("sym_{i:04}");
        let src = format!("pub fn {sym}(x: u32) -> u32 {{ x.wrapping_add({i}) }}\n");
        std::fs::write(anchor.join(&rel), &src).expect("write rust file");
        file_specs.push((rel, sym, src.len() as i64));
    }

    git(&anchor, &["add", "."]);
    git(
        &anchor,
        &[
            "-c",
            "user.name=bench",
            "-c",
            "user.email=bench@example.invalid",
            "commit",
            "-q",
            "-m",
            "seed 2000 files",
        ],
    );

    let head_sha = git(&anchor, &["rev-parse", "HEAD"]);
    trust_repo(&anchor);

    let db = devmap_query::paths::store_path(&anchor);
    std::fs::create_dir_all(db.parent().unwrap()).expect("mkdir store dir");
    let store = devmap_store::Store::open(&db).expect("open store");
    store.bind_repo_root(&anchor).expect("bind repo root");
    drop(store);

    let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity("rust");
    let engine_json = serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
        grammar: "rust".to_string(),
        grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
    })
    .unwrap();

    let mut conn = rusqlite::Connection::open(&db).expect("open sqlite");
    let tx = conn.transaction().expect("begin tx");
    let root_str = anchor.to_string_lossy().into_owned();
    let resolver_epoch = devmap_resolve::resolver::RESOLUTION_REUSE_EPOCH;
    tx.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 0.0, ?1, ?2, ?3)",
        (
            &head_sha,
            format!(
                r#"{{"total_files":{TOTAL_INDEXED_FILES},"total_symbols":{TOTAL_INDEXED_FILES},"total_edges":{TOTAL_INDEXED_FILES},"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0,"resolver_epoch":{resolver_epoch}}}"#
            ),
            &root_str,
        ),
    )
    .expect("insert generation");

    for (idx, (path, sym, span_end)) in file_specs.iter().enumerate() {
        let id = (idx + 1) as i64;
        let qname = format!("{path}::{sym}");
        let extraction_json = serde_json::json!({
            "file_path": path,
            "language": "rust",
            "content_hash": id as u64,
            "parse_outcome": "Clean",
            "symbols": [{
                "name": sym,
                "qualified_name": &qname,
                "kind": "Function",
                "span": { "start_byte": 0, "end_byte": *span_end as usize },
                "is_exported": true
            }],
            "imports": [],
            "calls": []
        })
        .to_string();

        tx.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, path))
            .expect("insert path");
        tx.execute(
            "INSERT INTO file_payloads
               (payload_id, file_id, content_hash, language,
                parse_outcome_json, engine_json, extraction_json,
                entry_wiring_json, grammar_version, analyzer_version)
             VALUES (?1, ?1, ?2, 'rust', '\"Clean\"', ?3, ?4, '[]', ?5, ?6)",
            (
                id,
                id,
                &engine_json,
                &extraction_json,
                &grammar_ver,
                &analyzer_ver,
            ),
        )
        .expect("insert payload");
        tx.execute(
            "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
             VALUES (?1, ?1, 1, NULL)",
            [id],
        )
        .expect("insert file_row");
        tx.execute(
            "INSERT INTO payload_nodes
               (payload_id, ord_in_file, name, qualified_name, kind,
                span_start, span_end, is_exported)
             VALUES (?1, 0, ?2, ?3, 'Function', 0, ?4, 1)",
            (id, sym, &qname, *span_end),
        )
        .expect("insert payload_node");
    }
    for (idx, (_, sym, _)) in file_specs.iter().enumerate() {
        let id = (idx + 1) as i64;
        let next_idx = (idx + 1) % TOTAL_INDEXED_FILES;
        let next_id = (next_idx + 1) as i64;
        let next_sym = &file_specs[next_idx].1;
        tx.execute(
            "INSERT INTO edge_rows
               (edge_id, source_file_id, target_file_id,
                source_symbol, target_symbol, edge_kind, confidence,
                valid_from, valid_to)
             VALUES (?1, ?2, ?3, ?4, ?5, 'Calls', 0.95, 1, NULL)",
            (idx as i64, id, next_id, sym, next_sym),
        )
        .expect("insert edge_row");
    }
    tx.execute(
        "INSERT INTO build_history
           (generation_id, built_at, head_sha, files, symbols, edges,
            dead_confident, dead_ambiguous, parse_failed, languages_covered,
            build_ms, db_bytes)
         VALUES (1, 0.0, ?1, ?2, ?2, ?2, 0, 0, 0, 1, NULL, 0)",
        (&head_sha, TOTAL_INDEXED_FILES as i64),
    )
    .expect("insert build_history");
    tx.commit().expect("commit seed");
    drop(conn);

    // Materialize CSR sidecar once so compute_worktree_dirty_nodes_readonly and
    // sync_worktree_overlay have a valid CSR graph to map symbols against.
    waylode_lib::codeintel::open_repo_csr_graph(text(&anchor)).expect("build csr");

    let mut lanes = Vec::with_capacity(DIRTY_COUNTS.len());
    for dirty_count in DIRTY_COUNTS {
        let lane = root.join(format!("lane-{dirty_count}"));
        let branch = format!("bench/dirty-{dirty_count}");
        git(
            &anchor,
            &["worktree", "add", "-q", "-b", &branch, text(&lane)],
        );
        trust_repo(&lane);
        waylode_lib::codeintel::worktree_overlay::provision_worktree_devmap(&anchor, &lane)
            .expect("provision devmap");
        for i in 0..dirty_count {
            let rel = format!("src/mod_{i:04}.rs");
            let sym = format!("sym_{i:04}");
            let body = format!("pub fn {sym}(x: u32) -> u32 {{ x.wrapping_add({i} + 1) }}\n");
            std::fs::write(lane.join(&rel), body).expect("dirty file");
        }
        lanes.push((dirty_count, lane));
    }

    lanes
}

fn main() {
    let mut report = Report::new("worktree_dirty_nodes");
    let scratch = tempfile::tempdir().expect("tempdir");
    let lanes = build_fixture(scratch.path());

    let mut cases: Vec<Case<'_>> = Vec::new();
    for (dirty_count, lane) in &lanes {
        let dirty_count = *dirty_count;
        let lane_readonly = lane.clone();
        let lane_sync = lane.clone();

        let anchor_db = devmap_query::paths::store_path(lane.parent().unwrap().join("anchor"));
        let paths_for_baseline: Vec<String> = (0..dirty_count)
            .map(|i| format!("src/mod_{i:04}.rs"))
            .collect();
        let paths_for_batched = paths_for_baseline.clone();
        let db_baseline = anchor_db.clone();
        let db_batched = anchor_db;

        cases.push(
            Case::new(
                format!("baseline latest_symbols_for_file loop ({dirty_count} dirty)"),
                move || {
                    let store = devmap_store::Store::open_read_only(&db_baseline)
                        .expect("open store read-only");
                    let started = Instant::now();
                    let (found, sql_stmts) = devmap_store::db::count_sql_statements(|| {
                        let mut total = 0u64;
                        for rel in &paths_for_baseline {
                            if let Some(page) = store
                                .latest_symbols_for_file(rel)
                                .expect("latest_symbols_for_file")
                            {
                                total += page.rows.len() as u64;
                            }
                        }
                        total
                    });
                    let elapsed = started.elapsed();
                    assert_eq!(found, dirty_count as u64);
                    Sample::default()
                        .counter("sql_stmts", sql_stmts as u64)
                        .counter("symbols", found)
                        .elapsed(elapsed)
                },
            )
            .ungated(),
        );

        cases.push(
            Case::new(
                format!("batched latest_symbols_for_files ({dirty_count} dirty)"),
                move || {
                    let store = devmap_store::Store::open_read_only(&db_batched)
                        .expect("open store read-only");
                    let started = Instant::now();
                    let (found, sql_stmts) = devmap_store::db::count_sql_statements(|| {
                        let page = store
                            .latest_symbols_for_files(&paths_for_batched)
                            .expect("latest_symbols_for_files")
                            .expect("generation present");
                        page.rows_by_path.values().map(|v| v.len() as u64).sum()
                    });
                    let elapsed = started.elapsed();
                    assert_eq!(found, dirty_count as u64);
                    Sample::default()
                        .counter("sql_stmts", sql_stmts as u64)
                        .counter("symbols", found)
                        .elapsed(elapsed)
                },
            )
            .ungated(),
        );

        cases.push(
            Case::new(
                format!("compute_worktree_dirty_nodes_readonly ({dirty_count} dirty)"),
                move || {
                    let started = Instant::now();
                    let (res, sql_stmts) = devmap_store::db::count_sql_statements(|| {
                        waylode_lib::codeintel::worktree_overlay::benchmark_worktree_dirty_nodes_readonly(
                            text(&lane_readonly),
                        )
                    });
                    let elapsed = started.elapsed();
                    let (dirty_nodes, truncated) = res.expect("dirty nodes readonly");
                    assert!(!truncated, "unexpected truncation at {dirty_count}");
                    assert_eq!(
                        dirty_nodes, dirty_count as u64,
                        "expected {dirty_count} dirty nodes"
                    );
                    Sample::default()
                        .counter("sql_stmts", sql_stmts as u64)
                        .counter("dirty_nodes", dirty_nodes)
                        .elapsed(elapsed)
                },
            )
            .ungated(),
        );

        cases.push(
            Case::new(
                format!("sync_worktree_overlay ({dirty_count} dirty)"),
                move || {
                    let started = Instant::now();
                    let (res, sql_stmts) = devmap_store::db::count_sql_statements(|| {
                        waylode_lib::codeintel::sync_worktree_overlay(text(&lane_sync))
                    });
                    let elapsed = started.elapsed();
                    let report = res.expect("sync_worktree_overlay");
                    assert_eq!(report.modified_files, dirty_count);
                    assert_eq!(report.dirty_nodes, dirty_count);
                    Sample::default()
                        .counter("sql_stmts", sql_stmts as u64)
                        .counter("dirty_nodes", report.dirty_nodes as u64)
                        .elapsed(elapsed)
                },
            )
            .ungated(),
        );
    }

    let rows = interleave(cases, report.opts.samples(5), report.opts.warmup(1));
    report.extend(rows);
    report.finish();
}
