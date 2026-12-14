//! Repeated-run collision radar and edit-hook accuracy evaluation harness.
//!
//! Evaluates Waylode's collision detectors against the committed labeled corpus
//! (`src-tauri/benches/corpus/collision_corpus.json`) alongside file-path overlap
//! and `git merge-tree` baselines across four scenario groups:
//!
//! 1. Group A — `entity_collision` (same-file symbol vs line vs disjoint edits)
//! 2. Group B — Layer 2 `caller_callee_1hop` semantic conflicts
//! 3. Group C — Pair-cap prioritization (>32 / >64 pairs) and `CollisionMemo` 5s blind window
//! 4. Group D — Mixed-vendor pre-edit collision guard coverage and hook latency
//!
//! Run with:
//!   `cargo bench --manifest-path src-tauri/Cargo.toml --no-default-features --bench collision_accuracy`

mod common;

use common::fixture::{git, trust_repo};
use devmap_store::Store;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use waylode_lib::engine::agent_bus::{
    register_or_update_lane_with_conflicts, scan_parallel_agent_radar, MAX_ODB_RADAR_PAIRS,
};
use waylode_lib::engine::object_quarantine::MergeCandidate;
use waylode_lib::engine::worktree::WorktreeInfo;
use waylode_lib::hooks::{self, HookInput, PermissionDecision};
use waylode_lib::insights::{
    claims, classify_overlapping_path, collision_for_path_memoized, merge_conflicts, CollisionItem,
    CollisionParty, EntityCollisionKind,
};

#[derive(Debug, Deserialize)]
struct Corpus {
    entity_collision_cases: Vec<EntityCase>,
    semantic_1hop_cases: Vec<SemanticCase>,
    mixed_vendor_cases: Vec<MixedVendorCase>,
}

#[derive(Debug, Deserialize)]
struct SymbolSpec {
    name: String,
    kind: String,
    span_start: usize,
    span_end: usize,
    is_exported: bool,
}

#[derive(Debug, Deserialize)]
struct EntityCase {
    id: String,
    language: String,
    file: String,
    expected_conflict: bool,
    #[allow(dead_code)]
    category: String,
    base: String,
    edit_a: String,
    edit_b: String,
    symbols: Vec<SymbolSpec>,
}

#[derive(Debug, Deserialize)]
struct SemanticCase {
    id: String,
    expected_conflict: bool,
    #[allow(dead_code)]
    category: String,
    caller_base: String,
    caller_edit: String,
    callee_base: String,
    callee_edit: String,
}

#[derive(Debug, Deserialize)]
struct MixedVendorCase {
    id: String,
    vendor: String,
    manifest: String,
    event: String,
    tool_name: String,
    payload_style: String,
}

#[derive(Debug, Default, Clone, Copy)]
struct Confusion {
    tp: usize,
    fp: usize,
    fn_: usize,
    tn: usize,
}

impl Confusion {
    fn record(&mut self, expected: bool, predicted: bool) {
        match (expected, predicted) {
            (true, true) => self.tp += 1,
            (false, true) => self.fp += 1,
            (true, false) => self.fn_ += 1,
            (false, false) => self.tn += 1,
        }
    }

    fn precision(&self) -> f64 {
        let denom = self.tp + self.fp;
        if denom == 0 {
            1.0
        } else {
            self.tp as f64 / denom as f64
        }
    }

    fn recall(&self) -> f64 {
        let denom = self.tp + self.fn_;
        if denom == 0 {
            1.0
        } else {
            self.tp as f64 / denom as f64
        }
    }

    fn miss_rate(&self) -> f64 {
        1.0 - self.recall()
    }
}

fn write_file(root: &Path, rel: &str, content: &str) {
    let p = root.join(rel);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).expect("mkdir parent");
    }
    fs::write(&p, content).expect("write file");
}

fn git_head(repo: &Path) -> String {
    let out = std::process::Command::new("git")
        .current_dir(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("git rev-parse HEAD");
    assert!(out.status.success(), "git rev-parse HEAD failed");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn git_merge_tree_conflicts(repo: &Path, oid_a: &str, oid_b: &str) -> bool {
    let out = std::process::Command::new("git")
        .current_dir(repo)
        .args(["merge-tree", "--write-tree", oid_a, oid_b])
        .output()
        .expect("git merge-tree");
    !out.status.success()
}

fn init_git_repo(dir: &Path) {
    git(dir, &["init", "-q", "-b", "main"]);
    git(dir, &["config", "user.email", "bench@waylode.local"]);
    git(dir, &["config", "user.name", "Waylode Bench"]);
    git(dir, &["config", "commit.gpgsign", "false"]);
    trust_repo(dir);
}

fn seed_devmap_store_for_files(
    repo: &Path,
    head_sha: &str,
    files: &[(&str, &str, &str, &[SymbolSpec])],
    edges: &[(&str, &str, &str, &str)],
) {
    let db = devmap_query::paths::store_path(repo);
    if let Some(parent) = db.parent() {
        fs::create_dir_all(parent).expect("mkdir devmap dir");
    }
    let store = Store::open(&db).expect("open devmap store");
    drop(store);

    let conn = rusqlite::Connection::open(&db).expect("open sqlite");
    let root = repo.to_string_lossy().into_owned();
    let total_symbols: usize = files.iter().map(|(_, _, _, s)| s.len()).sum();
    let analysis_json = format!(
        r#"{{"total_files":{},"total_symbols":{},"total_edges":{},"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}}"#,
        files.len(),
        total_symbols,
        edges.len()
    );
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 0.0, ?1, ?2, ?3)",
        (head_sha, &analysis_json, &root),
    )
    .expect("insert generation");

    let mut path_ids: HashMap<&str, i64> = HashMap::new();
    for (idx, (rel, lang, content, syms)) in files.iter().enumerate() {
        let id = (idx + 1) as i64;
        let content_hash = devmap_extract::source_identity(content) as i64;
        path_ids.insert(*rel, id);
        conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (id, *rel))
            .expect("insert path");
        conn.execute(
            "INSERT INTO file_payloads
               (payload_id, file_id, content_hash, language,
                parse_outcome_json, engine_json, extraction_json,
                entry_wiring_json, grammar_version, analyzer_version)
             VALUES (?1, ?1, ?2, ?3, '\"Clean\"', '\"ConfigScanner\"', '{}', '[]', 'v1', 'v1')",
            (id, content_hash, *lang),
        )
        .expect("insert file_payload");
        conn.execute(
            "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
             VALUES (?1, ?1, 1, NULL)",
            [id],
        )
        .expect("insert file_row");
        for (ord, sym) in syms.iter().enumerate() {
            conn.execute(
                "INSERT INTO payload_nodes
                   (payload_id, ord_in_file, name, qualified_name, kind,
                    span_start, span_end, is_exported)
                 VALUES (?1, ?2, ?3, ?3, ?4, ?5, ?6, ?7)",
                (
                    id,
                    ord as i64,
                    &sym.name,
                    &sym.kind,
                    sym.span_start as i64,
                    sym.span_end as i64,
                    i64::from(sym.is_exported),
                ),
            )
            .expect("insert payload_node");
            let fts_rowid = (id << 24) | (ord as i64);
            conn.execute(
                "INSERT INTO nodes_fts (rowid, name, qualified_name, path)
                 VALUES (?1, ?2, ?2, ?3)",
                (fts_rowid, &sym.name, *rel),
            )
            .expect("insert nodes_fts");
        }
    }

    for (edge_idx, (src_file, dst_file, src_sym, dst_sym)) in edges.iter().enumerate() {
        let src_id = path_ids[*src_file];
        let dst_id = path_ids[*dst_file];
        conn.execute(
            "INSERT INTO edge_rows
               (edge_id, source_file_id, target_file_id,
                source_symbol, target_symbol, edge_kind, confidence,
                valid_from, valid_to)
             VALUES (?1, ?2, ?3, ?4, ?5, 'Calls', 1.0, 1, NULL)",
            ((edge_idx + 1) as i64, src_id, dst_id, *src_sym, *dst_sym),
        )
        .expect("insert edge_row");
    }
    drop(conn);

    if !edges.is_empty() {
        let _ = waylode_lib::codeintel::open_repo_csr_graph(&root).expect("materialize csr");
    }
}

fn eval_group_a(cases: &[EntityCase]) -> (Confusion, Confusion, Confusion, Duration) {
    let started = Instant::now();
    let mut filepath_cf = Confusion::default();
    let mut mergetree_cf = Confusion::default();
    let mut waylode_cf = Confusion::default();

    for case in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        let main_dir = tmp.path().join("main");
        let wt_b = tmp.path().join("wt-b");
        fs::create_dir_all(&main_dir).expect("mkdir main");
        init_git_repo(&main_dir);

        write_file(&main_dir, &case.file, &case.base);
        git(&main_dir, &["add", "."]);
        git(&main_dir, &["commit", "-q", "-m", "base"]);
        let head = git_head(&main_dir);

        git(
            &main_dir,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "lane/b",
                wt_b.to_str().unwrap(),
            ],
        );
        trust_repo(&wt_b);

        // Seed DevMap store on both worktrees at the shared HEAD.
        let file_entry = (
            case.file.as_str(),
            case.language.as_str(),
            case.base.as_str(),
            case.symbols.as_slice(),
        );
        seed_devmap_store_for_files(&main_dir, &head, &[file_entry], &[]);
        seed_devmap_store_for_files(&wt_b, &head, &[file_entry], &[]);

        // Apply uncommitted edits in both worktrees.
        write_file(&main_dir, &case.file, &case.edit_a);
        write_file(&wt_b, &case.file, &case.edit_b);

        // 1. Plain file-path overlap baseline: both worktrees modified the same file -> always predicts true.
        filepath_cf.record(case.expected_conflict, true);

        // 2. Waylode entity_collision verdict.
        let item = CollisionItem {
            path: case.file.clone(),
            worktrees: vec![
                CollisionParty {
                    path: main_dir.to_string_lossy().into_owned(),
                    branch: Some("main".into()),
                    agent_kind: String::new(),
                },
                CollisionParty {
                    path: wt_b.to_string_lossy().into_owned(),
                    branch: Some("lane/b".into()),
                    agent_kind: String::new(),
                },
            ],
            entity: None,
        };
        let verdict = classify_overlapping_path(&item);
        let waylode_pred = verdict.kind != EntityCollisionKind::DisjointSymbols;
        waylode_cf.record(case.expected_conflict, waylode_pred);

        // 3. git merge-tree baseline (commit both sides to compare 3-way textual merge).
        git(&main_dir, &["add", "--", &case.file]);
        git(&main_dir, &["commit", "-q", "-m", "edit-a"]);
        let oid_a = git_head(&main_dir);

        git(&wt_b, &["add", "--", &case.file]);
        git(&wt_b, &["commit", "-q", "-m", "edit-b"]);
        let oid_b = git_head(&wt_b);

        let mt_pred = git_merge_tree_conflicts(&main_dir, &oid_a, &oid_b);
        mergetree_cf.record(case.expected_conflict, mt_pred);

        let _ = &case.id;
    }

    (filepath_cf, mergetree_cf, waylode_cf, started.elapsed())
}

fn find_symbol_span(src: &str, signature_prefix: &str) -> (usize, usize) {
    let start = src
        .find(signature_prefix)
        .unwrap_or_else(|| panic!("missing `{signature_prefix}` in:\n{src}"));
    // Find matching closing brace at top-level.
    let mut depth = 0usize;
    let mut seen_open = false;
    for (rel_idx, ch) in src[start..].char_indices() {
        match ch {
            '{' => {
                depth += 1;
                seen_open = true;
            }
            '}' => {
                depth = depth.saturating_sub(1);
                if seen_open && depth == 0 {
                    return (start, start + rel_idx + 1);
                }
            }
            _ => {}
        }
    }
    (start, src.len())
}

fn eval_group_b(cases: &[SemanticCase]) -> (Confusion, Confusion, Confusion, Duration) {
    let started = Instant::now();
    let mut filepath_cf = Confusion::default();
    let mut mergetree_cf = Confusion::default();
    let mut waylode_cf = Confusion::default();

    for case in cases {
        let tmp = tempfile::tempdir().expect("tempdir");
        let anchor = tmp.path().join("anchor");
        let wt_a = tmp.path().join("wt-caller");
        let wt_b = tmp.path().join("wt-callee");
        fs::create_dir_all(&anchor).expect("mkdir anchor");
        init_git_repo(&anchor);

        write_file(&anchor, "src/caller.rs", &case.caller_base);
        write_file(&anchor, "src/callee.rs", &case.callee_base);
        git(&anchor, &["add", "."]);
        git(&anchor, &["commit", "-q", "-m", "base"]);
        let head = git_head(&anchor);

        let caller_span = find_symbol_span(&case.caller_base, "pub fn run_job");
        let compute_span = find_symbol_span(&case.callee_base, "pub fn compute");
        let unrelated_span = find_symbol_span(&case.callee_base, "pub fn unrelated");

        let caller_syms = vec![SymbolSpec {
            name: "run_job".into(),
            kind: "Function".into(),
            span_start: caller_span.0,
            span_end: caller_span.1,
            is_exported: true,
        }];
        let callee_syms = vec![
            SymbolSpec {
                name: "compute".into(),
                kind: "Function".into(),
                span_start: compute_span.0,
                span_end: compute_span.1,
                is_exported: true,
            },
            SymbolSpec {
                name: "unrelated".into(),
                kind: "Function".into(),
                span_start: unrelated_span.0,
                span_end: unrelated_span.1,
                is_exported: true,
            },
        ];

        seed_devmap_store_for_files(
            &anchor,
            &head,
            &[
                ("src/caller.rs", "rust", &case.caller_base, &caller_syms),
                ("src/callee.rs", "rust", &case.callee_base, &callee_syms),
            ],
            &[("src/caller.rs", "src/callee.rs", "run_job", "compute")],
        );

        git(
            &anchor,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "lane/caller",
                wt_a.to_str().unwrap(),
            ],
        );
        git(
            &anchor,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "lane/callee",
                wt_b.to_str().unwrap(),
            ],
        );
        trust_repo(&wt_a);
        trust_repo(&wt_b);

        write_file(&wt_a, "src/caller.rs", &case.caller_edit);
        write_file(&wt_b, "src/callee.rs", &case.callee_edit);

        // File-path overlap baseline: edits are in different files -> always false.
        filepath_cf.record(case.expected_conflict, false);

        // Waylode Layer 2 caller_callee_1hop radar.
        let report =
            scan_parallel_agent_radar(anchor.to_str().unwrap()).expect("scan_parallel_agent_radar");
        let waylode_pred = report
            .semantic_conflicts
            .iter()
            .any(|c| c.relation == "caller_callee_1hop" && c.caller_callee_linked_nodes >= 1);
        waylode_cf.record(case.expected_conflict, waylode_pred);

        // git merge-tree baseline: commit both sides -> different files always merge cleanly.
        git(&wt_a, &["add", "--", "src/caller.rs"]);
        git(&wt_a, &["commit", "-q", "-m", "caller-edit"]);
        let oid_a = git_head(&wt_a);
        git(&wt_b, &["add", "--", "src/callee.rs"]);
        git(&wt_b, &["commit", "-q", "-m", "callee-edit"]);
        let oid_b = git_head(&wt_b);
        let mt_pred = git_merge_tree_conflicts(&anchor, &oid_a, &oid_b);
        mergetree_cf.record(case.expected_conflict, mt_pred);

        let _ = &case.id;
    }

    (filepath_cf, mergetree_cf, waylode_cf, started.elapsed())
}

#[derive(Debug)]
struct GroupCResult {
    pair_cap_radar_caught: bool,
    pair_cap_merge_caught: bool,
    pairs_total: u32,
    pairs_checked: u32,
    pairs_unmeasured: u32,
    truncated: bool,
    memo_blind_window_caught: bool,
    elapsed: Duration,
}

fn eval_group_c() -> GroupCResult {
    let started = Instant::now();

    // C1: 35 worktrees -> 595 pairs (> MAX_ODB_RADAR_PAIRS=32 and > MAX_MERGE_PAIRS=64).
    // Lanes 1..=32 touch disjoint files (34 `(main, lane_i)` pairs already exceed the 32-pair radar cap);
    // lanes 33 and 34 (the very last pair) both touch `src/shared.rs` with conflicting committed edits
    // plus dirty-file/claim overlap.
    let tmp = tempfile::tempdir().expect("tempdir");
    let main_dir = tmp.path().join("main");
    fs::create_dir_all(&main_dir).expect("mkdir main");
    init_git_repo(&main_dir);
    write_file(&main_dir, "src/shared.rs", "pub const V: u32 = 0;\n");
    for i in 1..=32 {
        write_file(
            &main_dir,
            &format!("src/f{i}.rs"),
            "pub const X: u32 = 0;\n",
        );
    }
    git(&main_dir, &["add", "."]);
    git(&main_dir, &["commit", "-q", "-m", "seed"]);
    let base_oid = git_head(&main_dir);

    let mut lanes: Vec<WorktreeInfo> = vec![WorktreeInfo {
        path: main_dir.to_string_lossy().into_owned(),
        name: "main".into(),
        head: base_oid.clone(),
        branch: Some("main".into()),
        is_bare: false,
        is_detached: false,
        is_main: true,
        is_locked: false,
        is_prunable: false,
        dirty_files: Some(0),
        diff_stat: None,
        main_divergence: None,
        active_routes: Vec::new(),
        scan_note: None,
        status_read: Default::default(),
    }];

    // Create 32 disjoint feature commits + 2 conflicting commits on `src/shared.rs`.
    let scratch = tmp.path().join("scratch");
    git(
        &main_dir,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            scratch.to_str().unwrap(),
            &base_oid,
        ],
    );
    trust_repo(&scratch);

    for i in 1..=34usize {
        git(&scratch, &["checkout", "-q", "--detach", &base_oid]);
        if i <= 32 {
            write_file(
                &scratch,
                &format!("src/f{i}.rs"),
                &format!("pub const X: u32 = {i};\n"),
            );
        } else {
            write_file(
                &scratch,
                "src/shared.rs",
                &format!("pub const V: u32 = {i};\n"),
            );
        }
        git(&scratch, &["add", "."]);
        git(&scratch, &["commit", "-q", "-m", &format!("lane-{i}")]);
        let oid = git_head(&scratch);
        lanes.push(WorktreeInfo {
            path: tmp
                .path()
                .join(format!("lane-{i}"))
                .to_string_lossy()
                .into_owned(),
            name: format!("lane-{i}"),
            head: oid,
            branch: Some(format!("feat/lane-{i}")),
            is_bare: false,
            is_detached: false,
            is_main: false,
            is_locked: false,
            is_prunable: false,
            dirty_files: Some(1),
            diff_stat: None,
            main_divergence: None,
            active_routes: Vec::new(),
            scan_note: None,
            status_read: Default::default(),
        });
    }

    let lane_refs: Vec<&WorktreeInfo> = lanes.iter().collect();
    let mut active_paths = HashSet::new();
    for lane in &lanes[1..] {
        active_paths.insert(lane.path.clone());
    }
    let mut overlap_paths: HashMap<String, HashSet<String>> = HashMap::new();
    overlap_paths.insert(
        lanes[33].path.clone(),
        HashSet::from(["src/shared.rs".to_string()]),
    );
    overlap_paths.insert(
        lanes[34].path.clone(),
        HashSet::from(["src/shared.rs".to_string()]),
    );

    let mc_radar = merge_conflicts::merge_conflicts_from_lanes_with_overlaps(
        &main_dir,
        &lane_refs,
        Some(&active_paths),
        Some(&overlap_paths),
        MAX_ODB_RADAR_PAIRS,
        Duration::from_secs(15),
    );
    let pair_cap_radar_caught = mc_radar.items.iter().any(|item| {
        matches!(item.verdict, MergeCandidate::Conflict { .. })
            && ((item.a_path == lanes[33].path && item.b_path == lanes[34].path)
                || (item.a_path == lanes[34].path && item.b_path == lanes[33].path))
    });

    let mc_full = merge_conflicts::merge_conflicts_from_lanes_with_overlaps(
        &main_dir,
        &lane_refs,
        Some(&active_paths),
        Some(&overlap_paths),
        merge_conflicts::MAX_MERGE_PAIRS,
        Duration::from_secs(15),
    );
    let pair_cap_merge_caught = mc_full.items.iter().any(|item| {
        matches!(item.verdict, MergeCandidate::Conflict { .. })
            && ((item.a_path == lanes[33].path && item.b_path == lanes[34].path)
                || (item.a_path == lanes[34].path && item.b_path == lanes[33].path))
    });

    // C2: CollisionMemo 5-second negative TTL blind window after local claim write.
    let tmp2 = tempfile::tempdir().expect("tempdir memo");
    let memo_main = tmp2.path().join("main");
    let memo_wt_b = tmp2.path().join("wt-b");
    fs::create_dir_all(&memo_main).expect("mkdir memo main");
    init_git_repo(&memo_main);
    write_file(
        &memo_main,
        "src/contested.rs",
        "pub fn ping() -> u32 { 1 }\n",
    );
    git(&memo_main, &["add", "."]);
    git(&memo_main, &["commit", "-q", "-m", "seed"]);
    git(
        &memo_main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "memo/b",
            memo_wt_b.to_str().unwrap(),
        ],
    );
    trust_repo(&memo_wt_b);

    let main_str = memo_main.to_string_lossy().into_owned();
    let wt_b_str = memo_wt_b.to_string_lossy().into_owned();

    // Prime CollisionMemo with a clean negative scan.
    let first = collision_for_path_memoized(&main_str, "src/contested.rs");
    assert!(
        first.risk.items.is_empty(),
        "expected clean initial memo scan"
    );

    // Sibling worktree dirties `src/contested.rs` and writes a local claim immediately (< 5s).
    write_file(
        &memo_wt_b,
        "src/contested.rs",
        "pub fn ping() -> u32 { 2 }\n",
    );
    claims::record_observed(
        &memo_wt_b,
        "bench-sibling-session",
        "src/contested.rs",
        &wt_b_str,
        claims::now_ms(),
    )
    .expect("record_observed");
    let _ = register_or_update_lane_with_conflicts(
        &main_str,
        "bench-lane-b",
        "memo/b",
        Some(&wt_b_str),
        &[],
        &["src/contested.rs".into()],
        &[],
    );

    // Immediately re-scan via CollisionMemo (well inside the 5s TTL).
    let second = collision_for_path_memoized(&main_str, "src/contested.rs");
    let wt_b_canon = memo_wt_b.canonicalize().ok();
    let memo_blind_window_caught = second.risk.items.iter().any(|it| {
        it.path == "src/contested.rs"
            && it.worktrees.iter().any(|w| {
                std::path::Path::new(&w.path).canonicalize().ok() == wt_b_canon
                    || w.path == wt_b_str
            })
    });

    GroupCResult {
        pair_cap_radar_caught,
        pair_cap_merge_caught,
        pairs_total: mc_radar.pairs_total,
        pairs_checked: mc_radar.pairs_checked,
        pairs_unmeasured: mc_radar.pairs_unmeasured,
        truncated: mc_radar.truncated,
        memo_blind_window_caught,
        elapsed: started.elapsed(),
    }
}

fn matcher_matches(matcher: &str, tool_name: &str) -> bool {
    if matcher == "*" || matcher.is_empty() {
        return true;
    }
    if let Some(inner) = matcher
        .strip_prefix("^(")
        .and_then(|s| s.strip_suffix(")$"))
    {
        return inner.split('|').any(|part| part == tool_name);
    }
    if let Some(exact) = matcher.strip_prefix('^').and_then(|s| s.strip_suffix('$')) {
        return exact == tool_name;
    }
    matcher == tool_name
}

fn manifest_has_collision_guard(
    repo_root: &Path,
    rel_manifest: &str,
    event: &str,
    tool_name: &str,
) -> bool {
    let raw = fs::read_to_string(repo_root.join(rel_manifest)).expect("read manifest");
    let json: Value = serde_json::from_str(&raw).expect("parse manifest");

    // Claude / Codex / Cursor format: { "hooks": { "<event>": [ ... ] } }
    if let Some(entries) = json
        .get("hooks")
        .and_then(|h| h.get(event))
        .and_then(Value::as_array)
    {
        for entry in entries {
            let matcher = entry.get("matcher").and_then(Value::as_str).unwrap_or("");
            if !matcher_matches(matcher, tool_name) {
                continue;
            }
            if let Some(cmd) = entry.get("command").and_then(Value::as_str) {
                if cmd.contains("collision-guard") {
                    return true;
                }
            }
            if let Some(sub_hooks) = entry.get("hooks").and_then(Value::as_array) {
                if sub_hooks.iter().any(|h| {
                    h.get("command")
                        .and_then(Value::as_str)
                        .is_some_and(|c| c.contains("collision-guard"))
                }) {
                    return true;
                }
            }
        }
    }

    // Antigravity format: { "waylode": { "<event>": [ ... ] } }
    if let Some(entries) = json
        .get("waylode")
        .and_then(|h| h.get(event))
        .and_then(Value::as_array)
    {
        for entry in entries {
            let matcher = entry.get("matcher").and_then(Value::as_str).unwrap_or("");
            if !matcher_matches(matcher, tool_name) {
                continue;
            }
            if let Some(cmd) = entry.get("command").and_then(Value::as_str) {
                if cmd.contains("collision-guard") {
                    return true;
                }
            }
            if let Some(sub_hooks) = entry.get("hooks").and_then(Value::as_array) {
                if sub_hooks.iter().any(|h| {
                    h.get("command")
                        .and_then(Value::as_str)
                        .is_some_and(|c| c.contains("collision-guard"))
                }) {
                    return true;
                }
            }
        }
    }

    false
}

#[derive(Debug)]
struct GroupDResult {
    caught: usize,
    total: usize,
    per_vendor: HashMap<String, (usize, usize)>,
    latencies_ms: Vec<f64>,
    within_budget: bool,
}

fn eval_group_d(repo_root: &Path, cases: &[MixedVendorCase]) -> GroupDResult {
    let tmp = tempfile::tempdir().expect("tempdir vendor");
    let main_dir = tmp.path().join("main");
    let wt_b = tmp.path().join("wt-b");
    fs::create_dir_all(&main_dir).expect("mkdir main");
    init_git_repo(&main_dir);
    write_file(&main_dir, "src/shared.rs", "pub fn v() -> u32 { 1 }\n");
    git(&main_dir, &["add", "."]);
    git(&main_dir, &["commit", "-q", "-m", "base"]);
    git(
        &main_dir,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "vendor/b",
            wt_b.to_str().unwrap(),
        ],
    );
    trust_repo(&wt_b);
    // Sibling worktree B has uncommitted changes to src/shared.rs.
    write_file(&wt_b, "src/shared.rs", "pub fn v() -> u32 { 2 }\n");

    let target_abs = main_dir.join("src/shared.rs");
    let target_str = target_abs.to_string_lossy().into_owned();
    let cwd_str = main_dir.to_string_lossy().into_owned();

    let mut caught = 0usize;
    let mut per_vendor: HashMap<String, (usize, usize)> = HashMap::new();
    let mut latencies_ms = Vec::new();
    let mut within_budget = true;

    for case in cases {
        let entry = per_vendor.entry(case.vendor.clone()).or_insert((0, 0));
        entry.1 += 1;

        let registered =
            manifest_has_collision_guard(repo_root, &case.manifest, &case.event, &case.tool_name);
        if !registered {
            continue;
        }

        let payload = match case.payload_style.as_str() {
            "claude" => json!({
                "hook_event_name": "PreToolUse",
                "session_id": format!("bench-{}", case.id),
                "cwd": cwd_str,
                "tool_name": case.tool_name,
                "tool_input": { "file_path": target_str },
            }),
            "codex_apply_patch" => json!({
                "hook_event_name": "PreToolUse",
                "session_id": format!("bench-{}", case.id),
                "cwd": cwd_str,
                "tool_name": "apply_patch",
                "tool_input": {
                    "patch": format!("*** Begin Patch\n*** Update File: src/shared.rs\n@@\n-pub fn v() -> u32 {{ 1 }}\n+pub fn v() -> u32 {{ 3 }}\n*** End Patch\n")
                },
            }),
            "cursor" => json!({
                "cursor_version": "3.20.7",
                "hook_event_name": "preToolUse",
                "conversation_id": format!("bench-{}", case.id),
                "workspace_roots": [cwd_str],
                "tool_name": case.tool_name,
                "tool_input": { "file_path": target_str },
            }),
            "cursor_path" => json!({
                "cursor_version": "3.20.7",
                "hook_event_name": "preToolUse",
                "conversation_id": format!("bench-{}", case.id),
                "workspace_roots": [cwd_str],
                "tool_name": case.tool_name,
                "tool_input": { "path": target_str },
            }),
            _ => json!({
                "hookEventName": "PreToolUse",
                "conversationId": format!("bench-{}", case.id),
                "workspacePaths": [cwd_str],
                "toolCall": { "name": case.tool_name, "args": { "Path": target_str } },
            }),
        };

        let input = HookInput::from_value(&payload);
        let t0 = Instant::now();
        let out = hooks::run_collision_guard(&input);
        let elapsed = t0.elapsed();
        latencies_ms.push(elapsed.as_secs_f64() * 1000.0);
        if elapsed >= hooks::BUDGET {
            within_budget = false;
        }

        let asked_or_denied = out
            .hook_specific_output
            .as_ref()
            .and_then(|h| h.permission_decision)
            .is_some_and(|d| matches!(d, PermissionDecision::Ask | PermissionDecision::Deny));
        if asked_or_denied {
            caught += 1;
            entry.0 += 1;
        }
    }

    GroupDResult {
        caught,
        total: cases.len(),
        per_vendor,
        latencies_ms,
        within_budget,
    }
}

fn main() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    // Hermetic HOME so trust writes never touch the user's real home directory.
    let hermetic_home = tempfile::tempdir().expect("hermetic home");
    std::env::set_var("HOME", hermetic_home.path());

    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repo root")
        .to_path_buf();
    let corpus_path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("benches/corpus/collision_corpus.json");
    let corpus: Corpus = serde_json::from_str(
        &fs::read_to_string(&corpus_path).expect("read collision_corpus.json"),
    )
    .expect("parse collision_corpus.json");

    let runs: usize = std::env::var("COLLISION_BENCH_RUNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(3)
        .max(1);

    println!("# Collision Accuracy Evaluation ({runs} repeated runs)");
    println!("Corpus: `{}`", corpus_path.display());

    let mut last_a = None;
    let mut last_b = None;
    let mut last_c = None;
    let mut last_d = None;
    let mut all_d_latencies = Vec::new();

    for run_idx in 1..=runs {
        let a = eval_group_a(&corpus.entity_collision_cases);
        let b = eval_group_b(&corpus.semantic_1hop_cases);
        let c = eval_group_c();
        let d = eval_group_d(&repo_root, &corpus.mixed_vendor_cases);
        all_d_latencies.extend(d.latencies_ms.iter().copied());
        println!(
            "Run {run_idx}/{runs}: Group A ({:.1}ms) | Group B ({:.1}ms) | Group C ({:.1}ms) | Group D ({}/{})",
            a.3.as_secs_f64() * 1000.0,
            b.3.as_secs_f64() * 1000.0,
            c.elapsed.as_secs_f64() * 1000.0,
            d.caught,
            d.total
        );
        last_a = Some(a);
        last_b = Some(b);
        last_c = Some(c);
        last_d = Some(d);
    }

    let (a_fp, a_mt, a_wl, _) = last_a.unwrap();
    let (b_fp, b_mt, b_wl, _) = last_b.unwrap();
    let c = last_c.unwrap();
    let d = last_d.unwrap();

    let fp_reduction = if a_fp.fp > 0 {
        (a_fp.fp.saturating_sub(a_wl.fp)) as f64 / a_fp.fp as f64 * 100.0
    } else {
        0.0
    };

    println!(
        "\n## Group A: entity_collision (n={})",
        corpus.entity_collision_cases.len()
    );
    println!("| Detector | TP | FP | FN | TN | Precision | Recall | Miss Rate |");
    println!("|---|---:|---:|---:|---:|---:|---:|---:|");
    for (name, cf) in [
        ("File-path overlap baseline", a_fp),
        ("git merge-tree baseline", a_mt),
        ("Waylode entity_collision", a_wl),
    ] {
        println!(
            "| {name} | {} | {} | {} | {} | {:.3} | {:.3} | {:.1}% |",
            cf.tp,
            cf.fp,
            cf.fn_,
            cf.tn,
            cf.precision(),
            cf.recall(),
            cf.miss_rate() * 100.0
        );
    }
    println!(
        "False-positive reduction vs plain file-path overlap: {:.1}%",
        fp_reduction
    );

    println!(
        "\n## Group B: Layer 2 caller_callee_1hop (n={})",
        corpus.semantic_1hop_cases.len()
    );
    println!("| Detector | TP | FP | FN | TN | Precision | Recall |");
    println!("|---|---:|---:|---:|---:|---:|---:|");
    for (name, cf) in [
        ("File-path overlap baseline", b_fp),
        ("git merge-tree baseline", b_mt),
        ("Waylode caller_callee_1hop", b_wl),
    ] {
        println!(
            "| {name} | {} | {} | {} | {} | {:.3} | {:.3} |",
            cf.tp,
            cf.fp,
            cf.fn_,
            cf.tn,
            cf.precision(),
            cf.recall()
        );
    }

    println!("\n## Group C: Pair-Cap Prioritization & CollisionMemo Blind Window");
    println!(
        "- Pair cap ({} total pairs, radar cap={}, merge cap={}): radar_caught={}, merge_caught={}, pairs_checked={}/{}, pairs_unmeasured={}, truncated={}",
        c.pairs_total,
        MAX_ODB_RADAR_PAIRS,
        merge_conflicts::MAX_MERGE_PAIRS,
        c.pair_cap_radar_caught,
        c.pair_cap_merge_caught,
        c.pairs_checked,
        c.pairs_total,
        c.pairs_unmeasured,
        c.truncated
    );
    println!(
        "- CollisionMemo 5s negative TTL after local claim write: caught={}",
        c.memo_blind_window_caught
    );

    all_d_latencies.sort_by(|a, b| a.total_cmp(b));
    let median_ms = all_d_latencies
        .get(all_d_latencies.len() / 2)
        .copied()
        .unwrap_or(0.0);
    let max_ms = all_d_latencies.last().copied().unwrap_or(0.0);

    println!(
        "\n## Group D: Mixed-Vendor Pre-Edit Collision Guard (n={})",
        d.total
    );
    println!(
        "- Overall pre-edit recall: {}/{} ({:.1}%)",
        d.caught,
        d.total,
        d.caught as f64 / d.total as f64 * 100.0
    );
    for vendor in ["claude", "codex", "cursor", "antigravity"] {
        let (hit, tot) = d.per_vendor.get(vendor).copied().unwrap_or((0, 0));
        println!("  - {vendor}: {hit}/{tot}");
    }
    println!(
        "- Hook latency across registered calls: median={median_ms:.1}ms, max={max_ms:.1}ms, within_budget={} (budget={:?})",
        d.within_budget,
        hooks::BUDGET
    );
}
