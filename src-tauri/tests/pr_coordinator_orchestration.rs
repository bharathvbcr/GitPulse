// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;
use waylode_lib::github::orchestrate::{plan_dry_run, PrPlanRequest, PR_REF_PREFIX};
use waylode_lib::github::pr_coordinator::PrCoordinator;
use waylode_lib::github::pr_order::{PrSnapshotEntry, PrSnapshotOptions};
use waylode_lib::procguard::LockedSpawn;

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Waylode Test")
        .env("GIT_AUTHOR_EMAIL", "test@waylode.local")
        .env("GIT_COMMITTER_NAME", "Waylode Test")
        .env("GIT_COMMITTER_EMAIL", "test@waylode.local")
        .output_locked()
        .expect("git command should spawn");
    assert!(
        out.status.success(),
        "git {:?} failed:\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    git(dir.path(), &["init", "-b", "main"]);
    common::trust_repo(dir.path());
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src/core.rs"),
        "pub fn core() -> i32 { 1 }\n",
    )
    .unwrap();
    fs::write(dir.path().join("src/app.rs"), "pub fn app() -> i32 { 2 }\n").unwrap();
    fs::write(dir.path().join("src/ui.rs"), "pub fn ui() -> i32 { 3 }\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "initial commit"]);
    dir
}

fn commit_pr_ref(
    repo: &Path,
    pr_number: u64,
    parent_ref: &str,
    rel_path: &str,
    content: &str,
    msg: &str,
) -> String {
    git(
        repo,
        &["checkout", "-B", &format!("tmp-pr-{pr_number}"), parent_ref],
    );
    let full = repo.join(rel_path);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&full, content).unwrap();
    git(repo, &["add", rel_path]);
    git(repo, &["commit", "-m", msg]);
    let sha = git(repo, &["rev-parse", "HEAD"]);
    git(
        repo,
        &["update-ref", &format!("{PR_REF_PREFIX}{pr_number}"), &sha],
    );
    git(repo, &["checkout", "main"]);
    git(repo, &["branch", "-D", &format!("tmp-pr-{pr_number}")]);
    sha
}

fn write_devmap_edge(repo: &Path, from_file: &str, to_file: &str) {
    let path = waylode_lib::devmap::viz::code_graph_path(repo);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let graph = serde_json::json!({
        "nodes": [
            { "id": "n1", "path": from_file },
            { "id": "n2", "path": to_file }
        ],
        "edges": [
            { "source": "n1", "target": "n2", "kind": "imports" }
        ]
    });
    fs::write(path, serde_json::to_string_pretty(&graph).unwrap()).unwrap();
}

fn collect_git_objects(repo: &Path) -> BTreeSet<String> {
    let objects_dir = repo.join(".git/objects");
    let mut set = BTreeSet::new();
    if let Ok(entries) = fs::read_dir(&objects_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if entry.path().is_dir() {
                if let Ok(sub) = fs::read_dir(entry.path()) {
                    for s in sub.flatten() {
                        set.insert(format!("{name}/{}", s.file_name().to_string_lossy()));
                    }
                }
            }
        }
    }
    set
}

#[test]
fn offline_local_ref_snapshot_shares_cache_with_live_entries_and_invalidates_on_devmap_change() {
    common::unmetered_spawns();
    let dir = init_repo();
    let repo = dir.path();
    let base_sha = git(repo, &["rev-parse", "HEAD"]);

    let sha1 = commit_pr_ref(
        repo,
        1,
        "main",
        "src/core.rs",
        "pub fn core() -> i32 { 10 }\n",
        "update core",
    );
    let sha2 = commit_pr_ref(
        repo,
        2,
        "main",
        "src/app.rs",
        "pub fn app() -> i32 { 20 }\n",
        "update app",
    );
    write_devmap_edge(repo, "src/app.rs", "src/core.rs");

    let repo_str = repo.to_string_lossy().to_string();
    let coordinator = PrCoordinator::for_repo(&repo_str);
    let report = coordinator
        .order_snapshot_from_local_refs(&repo_str, Some("HEAD"), None, PrSnapshotOptions::default())
        .expect("offline local ref snapshot should succeed");

    assert!(report.devmap_available);
    assert!(!report.from_cache);
    assert_eq!(report.order.len(), 2);
    assert_eq!(report.order[0].number, 1);
    assert_eq!(report.order[1].number, 2);
    assert!(report
        .dependencies
        .iter()
        .any(|d| d.upstream_pr == 1 && d.downstream_pr == 2));

    // Calling with live entries that resolve to the same base_sha and head_shas
    // must hit the exact same PrCoordinator cache entry.
    let live_entries = vec![
        PrSnapshotEntry {
            number: 1,
            title: "PR #1".to_string(),
            head_ref: format!("{PR_REF_PREFIX}1"),
            head_oid: sha1,
            base_ref: "main".to_string(),
            base_oid: Some(base_sha.clone()),
            url: String::new(),
            is_draft: false,
        },
        PrSnapshotEntry {
            number: 2,
            title: "PR #2".to_string(),
            head_ref: format!("{PR_REF_PREFIX}2"),
            head_oid: sha2,
            base_ref: "main".to_string(),
            base_oid: Some(base_sha),
            url: String::new(),
            is_draft: false,
        },
    ];
    let cached =
        coordinator.order_snapshot_from_entries(repo, live_entries, PrSnapshotOptions::default());
    assert!(cached.from_cache, "expected shared cache hit");
    assert_eq!(cached.order[0].number, 1);
    assert_eq!(cached.order[1].number, 2);

    // Flip the DevMap edge -> fingerprint changes -> cache invalidates immediately.
    write_devmap_edge(repo, "src/core.rs", "src/app.rs");
    let refreshed = coordinator
        .order_snapshot_from_local_refs(&repo_str, Some("HEAD"), None, PrSnapshotOptions::default())
        .expect("refreshed snapshot should succeed");
    assert!(!refreshed.from_cache, "DevMap change must invalidate cache");
    assert_eq!(refreshed.order[0].number, 2);
    assert_eq!(refreshed.order[1].number, 1);
}

#[test]
fn snapshot_respects_configurable_max_prs_and_warns_on_truncation() {
    common::unmetered_spawns();
    let dir = init_repo();
    let repo = dir.path();

    for n in 1..=4 {
        commit_pr_ref(
            repo,
            n,
            "main",
            &format!("src/file_{n}.rs"),
            &format!("pub fn f{n}() -> i32 {{ {n} }}\n"),
            &format!("add file {n}"),
        );
    }

    let repo_str = repo.to_string_lossy().to_string();
    let coordinator = PrCoordinator::for_repo(&repo_str);
    let opts = PrSnapshotOptions {
        max_prs: 2,
        ..PrSnapshotOptions::default()
    };
    let report = coordinator
        .order_snapshot_from_local_refs(&repo_str, Some("HEAD"), None, opts)
        .expect("truncated snapshot should succeed");

    assert_eq!(report.prs_total, 4);
    assert!(report.truncated);
    assert_eq!(report.order.len(), 2);
    assert!(
        report.warnings.iter().any(|w| w.contains("2")),
        "expected truncation warning naming active cap 2, got: {:?}",
        report.warnings
    );
}

#[test]
fn plan_dry_run_unifies_devmap_and_stacked_order_surfaces_metadata_and_quarantines_objects() {
    common::unmetered_spawns();
    let dir = init_repo();
    let repo = dir.path();

    commit_pr_ref(
        repo,
        10,
        "main",
        "src/core.rs",
        "pub fn core() -> i32 { 100 }\n",
        "pr 10 core",
    );
    commit_pr_ref(
        repo,
        20,
        "main",
        "src/app.rs",
        "pub fn app() -> i32 { 200 }\n",
        "pr 20 app",
    );
    // PR 30 is stacked on PR 20.
    commit_pr_ref(
        repo,
        30,
        &format!("{PR_REF_PREFIX}20"),
        "src/ui.rs",
        "pub fn ui() -> i32 { 300 }\n",
        "pr 30 ui stacked on 20",
    );
    // PR 40 conflicts with PR 10 on src/core.rs.
    commit_pr_ref(
        repo,
        40,
        "main",
        "src/core.rs",
        "pub fn core() -> i32 { 400 }\n",
        "pr 40 conflicting core",
    );

    // DevMap says src/app.rs depends on src/core.rs => PR 20 depends on PR 10.
    write_devmap_edge(repo, "src/app.rs", "src/core.rs");

    let objects_before = collect_git_objects(repo);
    let refs_before = git(repo, &["show-ref"]);

    let req = PrPlanRequest {
        repo_path: repo.to_string_lossy().to_string(),
        base_ref: Some("HEAD".to_string()),
        ..Default::default()
    };

    let plan1 = plan_dry_run(&req).expect("plan_dry_run should succeed");
    let objects_after = collect_git_objects(repo);
    let refs_after = git(repo, &["show-ref"]);

    assert_eq!(
        objects_before, objects_after,
        "plan_dry_run must not write to .git/objects"
    );
    assert_eq!(
        refs_before, refs_after,
        "plan_dry_run must not modify .git/refs"
    );

    assert!(plan1.devmap_available);
    assert!(!plan1.truncated);
    assert!(!plan1.order_from_cache);

    let pos = |pr: u64| {
        plan1
            .actions
            .iter()
            .position(|a| a.pr_number == pr)
            .unwrap_or_else(|| panic!("PR #{pr} missing from actions"))
    };
    assert!(pos(10) < pos(20), "DevMap must order #10 before #20");
    assert!(pos(20) < pos(30), "stacked_on must order #20 before #30");

    let act20 = plan1.actions.iter().find(|a| a.pr_number == 20).unwrap();
    assert!(act20.depends_on.contains(&10));

    let act30 = plan1.actions.iter().find(|a| a.pr_number == 30).unwrap();
    assert!(act30.depends_on.contains(&20));

    assert!(plan1
        .dependencies
        .iter()
        .any(|d| d.upstream_pr == 10 && d.downstream_pr == 20));
    assert!(plan1
        .dependencies
        .iter()
        .any(|d| d.upstream_pr == 20 && d.downstream_pr == 30 && d.basis == "stacked_branch"));
    assert!(plan1
        .conflicts
        .iter()
        .any(|c| (c.pr_a == 10 && c.pr_b == 40) || (c.pr_a == 40 && c.pr_b == 10)));

    let act40 = plan1.actions.iter().find(|a| a.pr_number == 40).unwrap();
    assert!(act40.conflicts_with.contains(&10));

    // Re-running must produce identical plan_hash and hit PrCoordinator cache.
    let plan2 = plan_dry_run(&req).expect("second plan_dry_run should succeed");
    assert_eq!(plan1.plan_hash, plan2.plan_hash);
    assert!(plan2.order_from_cache);
}

/// Seeds a live DevMap SQLite store + CSR sidecar without `code_graph.json` or
/// `repo_map.json`, recording `src/app.rs::app` -> `src/core.rs::core`.
fn seed_live_devmap_store_and_csr(repo: &Path) -> String {
    let canon = repo.canonicalize().unwrap();
    let head_sha = git(&canon, &["rev-parse", "HEAD"]);
    let scanned = devmap_extract::scan_tree(&canon).unwrap();
    let hashes: std::collections::BTreeMap<String, u64> = scanned
        .file_hashes()
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
    let (grammar_ver, analyzer_ver) = devmap_extract::cache::current_payload_identity("rust");
    let engine_json = serde_json::to_string(&devmap_extract::ExtractionEngine::TreeSitter {
        grammar: "rust".to_string(),
        grammar_version: grammar_ver.parse::<u32>().unwrap_or(1),
    })
    .unwrap();

    let db = waylode_lib::codeintel::devmap_db_path(&canon.to_string_lossy());
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let store = devmap_store::Store::open(&db).unwrap();
    store.bind_repo_root(&canon).unwrap();
    drop(store);

    let root_str = canon.to_string_lossy().into_owned();
    let app_len = fs::read_to_string(canon.join("src/app.rs")).unwrap().len() as i64;
    let core_len = fs::read_to_string(canon.join("src/core.rs")).unwrap().len() as i64;
    let ui_len = fs::read_to_string(canon.join("src/ui.rs")).unwrap().len() as i64;

    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 1.0, ?1, ?2, ?3)",
        (
            &head_sha,
            r#"{"total_files":3,"total_symbols":3,"total_edges":1,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#,
            &root_str,
        ),
    )
    .unwrap();
    conn.execute(
        "UPDATE generations SET analysis_json = json_set(analysis_json, '$.resolver_epoch', ?1)",
        [devmap_resolve::resolver::RESOLUTION_REUSE_EPOCH],
    )
    .unwrap();

    let entries = [
        ("src/app.rs", "app", app_len),
        ("src/core.rs", "core", core_len),
        ("src/ui.rs", "ui", ui_len),
    ];
    for (idx, (path, sym, span_end)) in entries.iter().enumerate() {
        let id = (idx + 1) as i64;
        let raw_hash = *hashes.get(*path).expect("scanned hash");
        conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, *path))
            .unwrap();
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
        .unwrap();
        conn.execute(
            "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
             VALUES (?1, ?1, 1, NULL)",
            [id],
        )
        .unwrap();
        let qname = format!("{path}::{sym}");
        conn.execute(
            "INSERT INTO payload_nodes
               (payload_id, ord_in_file, name, qualified_name, kind,
                span_start, span_end, is_exported)
             VALUES (?1, 0, ?2, ?3, 'Function', 0, ?4, 1)",
            (id, *sym, &qname, *span_end),
        )
        .unwrap();
        conn.execute(
            "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
             VALUES (?1, ?2, ?3, ?4)",
            (id << 24, *sym, &qname, *path),
        )
        .unwrap();
    }
    conn.execute_batch(include_str!("fixtures/devmap_edge_rows.sql"))
        .unwrap();
    conn.execute(
        "INSERT INTO edge_rows
           (edge_id, source_file_id, target_file_id,
            source_symbol, target_symbol, edge_kind, confidence,
            valid_from, valid_to)
         VALUES
           (0, 1, 2, 'app', 'core', 'Calls', 0.95, 1, NULL)",
        [],
    )
    .unwrap();
    drop(conn);

    let store = devmap_store::Store::open(&db).unwrap();
    let (_, edge_index) = store.generation_edges_with_id().unwrap().unwrap();
    let csr_path = devmap_store::Store::csr_sidecar_path(&db);
    edge_index.to_csr_writer().write_to_file(&csr_path).unwrap();
    drop(store);
    head_sha
}

#[test]
fn live_devmap_store_orders_callee_before_caller_and_feeds_dry_run_with_stacked_branch() {
    common::unmetered_spawns();
    let dir = init_repo();
    let repo = dir.path();
    let base_sha = seed_live_devmap_store_and_csr(repo);

    assert!(!waylode_lib::devmap::viz::code_graph_path(repo).exists());
    assert!(!waylode_lib::devmap::repo_map_path(repo).exists());

    // PR #10 modifies caller (src/app.rs); PR #20 modifies callee (src/core.rs);
    // PR #21 is stacked on PR #20.
    let _sha10 = commit_pr_ref(
        repo,
        10,
        "main",
        "src/app.rs",
        "pub fn app() -> i32 { 20 }\n",
        "pr10 caller",
    );
    let _sha20 = commit_pr_ref(
        repo,
        20,
        "main",
        "src/core.rs",
        "pub fn core() -> i64 { 10 }\n",
        "pr20 callee",
    );
    let _sha21 = commit_pr_ref(
        repo,
        21,
        &format!("{PR_REF_PREFIX}20"),
        "src/ui.rs",
        "pub fn ui() -> i32 { 30 }\n",
        "pr21 stacked on pr20",
    );

    let objects_before = collect_git_objects(repo);
    let req = PrPlanRequest {
        repo_path: repo.to_string_lossy().to_string(),
        base_ref: Some("main".to_string()),
        ..Default::default()
    };
    let plan = plan_dry_run(&req).expect("plan_dry_run with live DevMap store");
    let objects_after = collect_git_objects(repo);
    assert_eq!(
        objects_before, objects_after,
        "live DevMap dry-run must not mutate .git/objects"
    );
    assert!(
        plan.devmap_available,
        "expected live DevMap store to be available; warnings={:?}",
        plan.warnings
    );
    assert!(
        plan.cycles.is_empty(),
        "unexpected cycles: {:?}",
        plan.cycles
    );

    let pos = |pr: u64| {
        plan.actions
            .iter()
            .position(|a| a.pr_number == pr)
            .unwrap_or_else(|| panic!("PR #{pr} missing"))
    };
    assert!(
        pos(20) < pos(10),
        "callee PR #20 must precede caller PR #10 via live DevMap CSR; deps={:?}",
        plan.dependencies
    );
    assert!(
        pos(20) < pos(21),
        "stacked parent PR #20 must precede child PR #21"
    );
    assert!(
        plan.dependencies.iter().any(|e| {
            e.upstream_pr == 20
                && e.downstream_pr == 10
                && e.basis == "symbol_call"
                && !e.evidence.is_empty()
        }),
        "expected symbol_call edge 20 -> 10 with symbol evidence, got: {:?}",
        plan.dependencies
    );
    assert!(plan
        .dependencies
        .iter()
        .any(|e| { e.upstream_pr == 20 && e.downstream_pr == 21 && e.basis == "stacked_branch" }));

    // Advancing the live DevMap store generation without touching JSON exports
    // must invalidate PrCoordinator cache.
    let plan_cached = plan_dry_run(&req).expect("cached plan_dry_run");
    assert!(plan_cached.order_from_cache);

    let canon = repo.canonicalize().unwrap();
    let db = waylode_lib::codeintel::devmap_db_path(&canon.to_string_lossy());
    let root_str = canon.to_string_lossy().into_owned();
    let conn = rusqlite::Connection::open(&db).unwrap();
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (2, 2.0, ?1, ?2, ?3)",
        (
            &base_sha,
            r#"{"total_files":3,"total_symbols":3,"total_edges":1,"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}"#,
            &root_str,
        ),
    )
    .unwrap();
    drop(conn);
    let store = devmap_store::Store::open(&db).unwrap();
    let (_, edge_index) = store.generation_edges_with_id().unwrap().unwrap();
    let csr_path = devmap_store::Store::csr_sidecar_path(&db);
    edge_index.to_csr_writer().write_to_file(&csr_path).unwrap();
    drop(store);

    let plan_after_gen = plan_dry_run(&req).expect("post-generation plan_dry_run");
    assert!(
        !plan_after_gen.order_from_cache,
        "advancing live DevMap store generation must invalidate cached PrOrderReport"
    );
}

#[test]
fn repo_map_symmetric_subsystem_neighbors_avoid_false_cycles_in_snapshot() {
    common::unmetered_spawns();
    let dir = init_repo();
    let repo = dir.path();
    let base_sha = git(repo, &["rev-parse", "main"]);

    let sha10 = commit_pr_ref(
        repo,
        10,
        "main",
        "src/app.rs",
        "pub fn app() -> i32 { 100 }\n",
        "pr10",
    );
    let sha20 = commit_pr_ref(
        repo,
        20,
        "main",
        "src/core.rs",
        "pub fn core() -> i32 { 200 }\n",
        "pr20",
    );

    let rm_path = waylode_lib::devmap::repo_map_path(repo);
    fs::create_dir_all(rm_path.parent().unwrap()).unwrap();
    fs::write(
        &rm_path,
        serde_json::to_string(&serde_json::json!({
            "subsystems": [
                {
                    "area": "app_sub",
                    "entry_points": ["src/app.rs"],
                    "neighbors": ["core_sub"]
                },
                {
                    "area": "core_sub",
                    "entry_points": ["src/core.rs"],
                    "neighbors": ["app_sub"]
                }
            ]
        }))
        .unwrap(),
    )
    .unwrap();

    let cache_dir = TempDir::new().unwrap();
    let coord = PrCoordinator::with_cache_dir(
        repo.to_path_buf(),
        cache_dir.path().to_path_buf(),
        10 * 1024 * 1024,
    );
    let entries = vec![
        PrSnapshotEntry {
            number: 10,
            title: "PR 10".into(),
            head_ref: "pr-10".into(),
            base_ref: "main".into(),
            head_oid: sha10,
            base_oid: Some(base_sha.clone()),
            url: String::new(),
            is_draft: false,
        },
        PrSnapshotEntry {
            number: 20,
            title: "PR 20".into(),
            head_ref: "pr-20".into(),
            base_ref: "main".into(),
            head_oid: sha20,
            base_oid: Some(base_sha),
            url: String::new(),
            is_draft: false,
        },
    ];

    let report = coord.order_snapshot_from_entries(repo, entries, PrSnapshotOptions::default());
    assert!(report.devmap_available);
    assert!(
        report.cycles.is_empty(),
        "symmetric repo_map.json neighbors must produce zero false cycles: {:?}",
        report.cycles
    );
    let nums: Vec<u64> = report.order.iter().map(|e| e.number).collect();
    assert_eq!(nums, vec![10, 20]);
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("symmetric") && w.contains("repo_map")),
        "expected advisory warning for symmetric repo_map neighbors, got: {:?}",
        report.warnings
    );
}

#[test]
fn live_devmap_store_missing_csr_falls_back_to_code_graph_with_warning() {
    common::unmetered_spawns();
    let dir = init_repo();
    let repo = dir.path();
    let base_sha = seed_live_devmap_store_and_csr(repo);

    // Remove the CSR sidecar while leaving the live SQLite database and a
    // static code_graph.json in place.
    let canon = repo.canonicalize().unwrap();
    let db = waylode_lib::codeintel::devmap_db_path(&canon.to_string_lossy());
    let csr_path = devmap_store::Store::csr_sidecar_path(&db);
    fs::remove_file(&csr_path).expect("remove csr sidecar");
    write_devmap_edge(repo, "src/app.rs", "src/core.rs");

    let sha10 = commit_pr_ref(
        repo,
        10,
        "main",
        "src/app.rs",
        "pub fn app() -> i32 { 101 }\n",
        "pr10",
    );
    let sha20 = commit_pr_ref(
        repo,
        20,
        "main",
        "src/core.rs",
        "pub fn core() -> i32 { 202 }\n",
        "pr20",
    );

    let cache_dir = TempDir::new().unwrap();
    let coord = PrCoordinator::with_cache_dir(
        repo.to_path_buf(),
        cache_dir.path().to_path_buf(),
        10 * 1024 * 1024,
    );
    let entries = vec![
        PrSnapshotEntry {
            number: 10,
            title: "PR 10".into(),
            head_ref: "pr-10".into(),
            base_ref: "main".into(),
            head_oid: sha10,
            base_oid: Some(base_sha.clone()),
            url: String::new(),
            is_draft: false,
        },
        PrSnapshotEntry {
            number: 20,
            title: "PR 20".into(),
            head_ref: "pr-20".into(),
            base_ref: "main".into(),
            head_oid: sha20,
            base_oid: Some(base_sha),
            url: String::new(),
            is_draft: false,
        },
    ];

    let report = coord.order_snapshot_from_entries(repo, entries, PrSnapshotOptions::default());
    assert!(report.devmap_available);
    let nums: Vec<u64> = report.order.iter().map(|e| e.number).collect();
    assert_eq!(
        nums,
        vec![20, 10],
        "fallback to code_graph.json must still order callee #20 before caller #10"
    );
    assert!(report
        .dependencies
        .iter()
        .any(|d| d.upstream_pr == 20 && d.downstream_pr == 10 && d.basis == "file_import"));
    assert!(
        report
            .warnings
            .iter()
            .any(|w| w.contains("CSR sidecar") && w.contains("falling back")),
        "expected honest degradation warning when CSR sidecar is missing, got: {:?}",
        report.warnings
    );
}
