// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reproducible Study 009 benchmark harness:
//! Hunk-Scoped Attribution & Bounded Multi-Hop CSR Semantic Collision Prediction.
//!
//! Usage:
//! ```bash
//! WAYLODE_RESEARCH_SEMANTIC_COLLISION=1 cargo run --manifest-path src-tauri/Cargo.toml \
//!   --no-default-features --features research-semantic-collision \
//!   --example waylode-semantic-collision -- --runs 5 --format markdown
//! ```

use devmap_query::RoaringBitmap;
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Instant;
use waylode_lib::codeintel::worktree_overlay::compute_worktree_dirty_nodes_readonly;
use waylode_lib::engine::agent_bus::compute_semantic_conflicts_multihop;
use waylode_lib::engine::research_semantic_collision::{
    require_runtime_flag, CsrSymbolTable, MultiHopConfig,
};
use waylode_lib::procguard::LockedSpawn;

struct BenchStats {
    median_ms: f64,
    iqr_ms: f64,
    min_ms: f64,
    max_ms: f64,
}

fn summarize(mut samples: Vec<f64>) -> BenchStats {
    samples.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let n = samples.len();
    let median = if n % 2 == 1 {
        samples[n / 2]
    } else {
        0.5 * (samples[n / 2 - 1] + samples[n / 2])
    };
    let q1 = samples[n / 4];
    let q3 = samples[(3 * n) / 4];
    BenchStats {
        median_ms: median,
        iqr_ms: (q3 - q1).max(0.0),
        min_ms: samples[0],
        max_ms: samples[n - 1],
    }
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

#[cfg(unix)]
fn process_cpu_and_rss() -> (f64, f64) {
    let mut usage = unsafe { std::mem::zeroed::<libc::rusage>() };
    let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    if rc != 0 {
        return (0.0, 0.0);
    }
    let user_ms =
        (usage.ru_utime.tv_sec as f64) * 1000.0 + (usage.ru_utime.tv_usec as f64) / 1000.0;
    let sys_ms = (usage.ru_stime.tv_sec as f64) * 1000.0 + (usage.ru_stime.tv_usec as f64) / 1000.0;
    #[cfg(target_os = "macos")]
    let rss_mib = (usage.ru_maxrss as f64) / (1024.0 * 1024.0);
    #[cfg(not(target_os = "macos"))]
    let rss_mib = (usage.ru_maxrss as f64) / 1024.0;
    (user_ms + sys_ms, rss_mib)
}

#[cfg(not(unix))]
fn process_cpu_and_rss() -> (f64, f64) {
    (0.0, 0.0)
}

fn dir_size_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                total += dir_size_bytes(&p);
            } else if let Ok(meta) = entry.metadata() {
                total += meta.len();
            }
        }
    }
    total
}

/// Baseline 1-hop CSR overlap counter (mirrors pre-Study-009 `compute_semantic_conflicts`).
fn baseline_1hop_conflict_pairs(
    overlays: &[(String, Option<String>, RoaringBitmap)],
    csr: &devmap_store::CsrGraphReader,
) -> BTreeSet<(usize, usize)> {
    let mut hits = BTreeSet::new();
    for i in 0..overlays.len() {
        let bits_a = &overlays[i].2;
        if bits_a.is_empty() {
            continue;
        }
        let vec_a = bits_a.to_vec();
        for (j, (_, _, bits_b)) in overlays.iter().enumerate().skip(i + 1) {
            if bits_b.is_empty() {
                continue;
            }
            let mut found = false;
            'outer: for &u in &vec_a {
                if bits_b.contains(u) {
                    found = true;
                    break;
                }
                for &t in csr.outgoing_edges(u) {
                    if t != u && bits_b.contains(t) {
                        found = true;
                        break 'outer;
                    }
                }
            }
            if !found {
                'outer_b: for &v in &bits_b.to_vec() {
                    for &t in csr.outgoing_edges(v) {
                        if t != v && bits_a.contains(t) {
                            found = true;
                            break 'outer_b;
                        }
                    }
                }
            }
            if found {
                hits.insert((i, j));
            }
        }
    }
    hits
}

struct ScaleResult {
    branches: usize,
    disjoint_hunk_pairs: usize,
    multihop_pairs: usize,
    baseline_fp_pct: f64,
    proto_fp_pct: f64,
    baseline_recall_pct: f64,
    proto_recall_pct: f64,
    recall_gain_pp: f64,
    baseline_latency: BenchStats,
    proto_latency: BenchStats,
    cpu_delta_ms: f64,
    peak_rss_mib: f64,
    disk_delta_kib: f64,
}

fn run_scale_benchmark(branches: usize, runs: usize) -> ScaleResult {
    let repo_dir = tempfile::tempdir().expect("temp repo");
    let repo = repo_dir.path();
    git(repo, &["init", "-q", "-b", "main"]);
    git(repo, &["config", "user.name", "Waylode Bench"]);
    git(repo, &["config", "user.email", "bench@waylode.dev"]);
    fs::create_dir_all(repo.join("src")).unwrap();

    // Allocate groups:
    // - 30% branches as disjoint-hunk pairs (2 branches editing alpha vs beta in same file)
    // - 30% branches as 2-hop breaking pairs (entry -> mid -> leaf)
    // - remaining branches as independent clean/single-file modules
    let disjoint_pairs = (branches * 3 / 20).max(1);
    let multihop_pairs = (branches * 3 / 20).max(1);
    let independent = branches.saturating_sub((disjoint_pairs + multihop_pairs) * 2);

    type SymbolSpanList = Vec<(String, i64, i64)>;
    let mut file_records: Vec<(String, SymbolSpanList)> = Vec::new();
    let mut edge_specs: Vec<(usize, usize, String, String)> = Vec::new();

    // 1. Disjoint-hunk shared files.
    for p in 0..disjoint_pairs {
        let rel = format!("src/shared_{p}.rs");
        let src = format!(
            "pub fn alpha_{p}() -> i32 {{\n    1\n}}\n\npub fn beta_{p}() -> i32 {{\n    2\n}}\n"
        );
        let a_start = src.find(&format!("pub fn alpha_{p}")).unwrap() as i64;
        let a_end = (src.find(&format!("pub fn beta_{p}")).unwrap() - 1) as i64;
        let b_start = src.find(&format!("pub fn beta_{p}")).unwrap() as i64;
        let b_end = src.len() as i64;
        fs::write(repo.join(&rel), &src).unwrap();
        file_records.push((
            rel,
            vec![
                (format!("alpha_{p}"), a_start, a_end),
                (format!("beta_{p}"), b_start, b_end),
            ],
        ));
    }

    // 2. Multi-hop 2-hop call chains: entry_p -> mid_p -> leaf_p.
    for p in 0..multihop_pairs {
        let leaf_rel = format!("src/leaf_{p}.rs");
        let mid_rel = format!("src/mid_{p}.rs");
        let entry_rel = format!("src/entry_{p}.rs");
        let leaf_src = format!("pub fn leaf_{p}() -> i32 {{ 1 }}\n");
        let mid_src = format!("pub fn mid_{p}() -> i32 {{ leaf_{p}() + 1 }}\n");
        let entry_src = format!("pub fn entry_{p}() -> i32 {{ mid_{p}() + 1 }}\n");
        fs::write(repo.join(&leaf_rel), &leaf_src).unwrap();
        fs::write(repo.join(&mid_rel), &mid_src).unwrap();
        fs::write(repo.join(&entry_rel), &entry_src).unwrap();
        let leaf_fid = file_records.len() + 1;
        file_records.push((
            leaf_rel,
            vec![(format!("leaf_{p}"), 0, leaf_src.len() as i64)],
        ));
        let mid_fid = file_records.len() + 1;
        file_records.push((mid_rel, vec![(format!("mid_{p}"), 0, mid_src.len() as i64)]));
        let entry_fid = file_records.len() + 1;
        file_records.push((
            entry_rel,
            vec![(format!("entry_{p}"), 0, entry_src.len() as i64)],
        ));
        edge_specs.push((entry_fid, mid_fid, format!("entry_{p}"), format!("mid_{p}")));
        edge_specs.push((mid_fid, leaf_fid, format!("mid_{p}"), format!("leaf_{p}")));
    }

    // 3. Independent files.
    for k in 0..independent {
        let rel = format!("src/indep_{k}.rs");
        let src = format!("pub fn indep_{k}() -> i32 {{ {k} }}\n");
        fs::write(repo.join(&rel), &src).unwrap();
        file_records.push((rel, vec![(format!("indep_{k}"), 0, src.len() as i64)]));
    }

    // Add a dummy caller file referencing alpha_p and beta_p so both are present in CSR.
    let caller_rel = "src/caller_hub.rs".to_string();
    let mut caller_src = String::from("pub fn hub() -> i32 {\n    0\n");
    for p in 0..disjoint_pairs {
        caller_src.push_str(&format!("    + alpha_{p}() + beta_{p}()\n"));
    }
    caller_src.push_str("}\n");
    fs::write(repo.join(&caller_rel), &caller_src).unwrap();
    let hub_fid = file_records.len() + 1;
    file_records.push((
        caller_rel,
        vec![("hub".to_string(), 0, caller_src.len() as i64)],
    ));
    for p in 0..disjoint_pairs {
        let shared_fid = p + 1;
        edge_specs.push((hub_fid, shared_fid, "hub".to_string(), format!("alpha_{p}")));
        edge_specs.push((hub_fid, shared_fid, "hub".to_string(), format!("beta_{p}")));
    }

    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", "seed benchmark corpus"]);

    let canon = fs::canonicalize(repo).unwrap();
    let head_sha = git(&canon, &["rev-parse", "HEAD"]);
    let repo_str = canon.to_string_lossy().into_owned();
    let view = waylode_lib::repository_trust::inspect(&repo_str).expect("inspect");
    waylode_lib::repository_trust::grant(&repo_str, &view.identity, true).expect("grant trust");
    waylode_lib::devmap::ensure_state_dir_excluded(&canon);

    for i in 0..branches {
        git(&canon, &["branch", &format!("agent/b-{i:03}")]);
    }

    let db = devmap_query::paths::store_path(&canon);
    fs::create_dir_all(db.parent().unwrap()).unwrap();
    let store = devmap_store::Store::open(&db).unwrap();
    store.bind_repo_root(&canon).unwrap();
    drop(store);

    let total_files = file_records.len();
    let total_symbols: usize = file_records.iter().map(|(_, syms)| syms.len()).sum();
    let total_edges = edge_specs.len();
    let conn = Connection::open(&db).unwrap();
    conn.execute(
        "INSERT INTO generations (id, created_at, head_sha, analysis_json, repo_root)
         VALUES (1, 0.0, ?1, ?2, ?3)",
        (
            &head_sha,
            format!(
                r#"{{"total_files":{total_files},"total_symbols":{total_symbols},"total_edges":{total_edges},"dead_symbols":[],"communities":[],"status":"Ok","unresolved_calls":0}}"#
            ),
            &repo_str,
        ),
    )
    .unwrap();

    for (idx, (path, syms)) in file_records.iter().enumerate() {
        let fid = (idx + 1) as i64;
        conn.execute("INSERT INTO paths (id, path) VALUES (?1, ?2)", (fid, path))
            .unwrap();
        conn.execute(
            "INSERT INTO file_payloads
               (payload_id, file_id, content_hash, language,
                parse_outcome_json, engine_json, extraction_json,
                entry_wiring_json, grammar_version, analyzer_version)
             VALUES (?1, ?1, ?1, 'rust', '\"Clean\"', '\"ConfigScanner\"', '{}', '[]', 'v1', 'v1')",
            [fid],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO file_rows (file_id, payload_id, valid_from, valid_to)
             VALUES (?1, ?1, 1, NULL)",
            [fid],
        )
        .unwrap();
        for (ord, (sym, s, e)) in syms.iter().enumerate() {
            let qname = format!("{path}::{sym}");
            conn.execute(
                "INSERT INTO payload_nodes
                   (payload_id, ord_in_file, name, qualified_name, kind,
                    span_start, span_end, is_exported)
                 VALUES (?1, ?2, ?3, ?4, 'Function', ?5, ?6, 1)",
                (fid, ord as i64, sym, &qname, *s, *e),
            )
            .unwrap();
        }
    }
    conn.execute_batch(include_str!("../tests/fixtures/devmap_edge_rows.sql"))
        .unwrap();
    for (eid, (src_fid, dst_fid, src_sym, dst_sym)) in edge_specs.iter().enumerate() {
        conn.execute(
            "INSERT INTO edge_rows
               (edge_id, source_file_id, target_file_id,
                source_symbol, target_symbol, edge_kind, confidence,
                valid_from, valid_to)
             VALUES (?1, ?2, ?3, ?4, ?5, 'Calls', 0.95, 1, NULL)",
            (
                eid as i64,
                *src_fid as i64,
                *dst_fid as i64,
                src_sym,
                dst_sym,
            ),
        )
        .unwrap();
    }
    drop(conn);

    let _csr = waylode_lib::codeintel::open_repo_csr_graph(&repo_str).unwrap();
    let store = devmap_store::Store::open(&db).unwrap();
    let csr = store.open_latest_csr_sidecar().unwrap().unwrap();
    let sym_table = CsrSymbolTable::from_store_and_csr(&store, &csr);

    // Map symbol name -> CSR node id for constructing overlays cleanly at 10, 50, 100 branches.
    let mut name_to_nid: BTreeMap<String, u32> = BTreeMap::new();
    for nid in 0..(csr.node_count() as u32) {
        if let Some(meta) = sym_table.get(nid) {
            name_to_nid.insert(meta.name.clone(), nid);
        }
    }

    // Verify live hunk-scoped worktree scan on a real worktree pair (alpha_0 vs beta_0).
    let wt_parent = tempfile::tempdir().unwrap();
    let wt_a = wt_parent.path().join("wt-a");
    let wt_b = wt_parent.path().join("wt-b");
    git(
        &canon,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt/a",
            wt_a.to_str().unwrap(),
        ],
    );
    git(
        &canon,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt/b",
            wt_b.to_str().unwrap(),
        ],
    );
    let va = waylode_lib::repository_trust::inspect(&wt_a.to_string_lossy()).unwrap();
    waylode_lib::repository_trust::grant(&wt_a.to_string_lossy(), &va.identity, true).unwrap();
    let vb = waylode_lib::repository_trust::inspect(&wt_b.to_string_lossy()).unwrap();
    waylode_lib::repository_trust::grant(&wt_b.to_string_lossy(), &vb.identity, true).unwrap();
    let s0 = fs::read_to_string(wt_a.join("src/shared_0.rs")).unwrap();
    fs::write(
        wt_a.join("src/shared_0.rs"),
        s0.replace("    1\n", "    111\n"),
    )
    .unwrap();
    fs::write(
        wt_b.join("src/shared_0.rs"),
        s0.replace("    2\n", "    222\n"),
    )
    .unwrap();
    let live_a =
        compute_worktree_dirty_nodes_readonly(wt_a.to_str().unwrap(), Some(&canon)).unwrap();
    let live_b =
        compute_worktree_dirty_nodes_readonly(wt_b.to_str().unwrap(), Some(&canon)).unwrap();
    assert!(
        live_a
            .dirty_nodes
            .to_vec()
            .iter()
            .all(|n| !live_b.dirty_nodes.contains(*n)),
        "live hunk-scoped scan must have zero overlap on disjoint hunks"
    );

    // Build baseline (whole-file) overlays vs prototype (hunk-scoped) overlays for all `branches`.
    let mut whole_file_overlays: Vec<(String, Option<String>, RoaringBitmap)> = Vec::new();
    let mut hunk_overlays: Vec<(String, Option<String>, RoaringBitmap)> = Vec::new();
    let mut disjoint_pair_indices: Vec<(usize, usize)> = Vec::new();
    let mut multihop_pair_indices: Vec<(usize, usize)> = Vec::new();

    for p in 0..disjoint_pairs {
        let a_nid = name_to_nid[&format!("alpha_{p}")];
        let b_nid = name_to_nid[&format!("beta_{p}")];
        let mut whole = RoaringBitmap::new();
        whole.insert(a_nid);
        whole.insert(b_nid);
        let mut hunk_a = RoaringBitmap::new();
        hunk_a.insert(a_nid);
        let mut hunk_b = RoaringBitmap::new();
        hunk_b.insert(b_nid);

        let idx_a = whole_file_overlays.len();
        whole_file_overlays.push((
            format!("wt/disjoint-a-{p}"),
            Some(format!("agent/b-{idx_a:03}")),
            whole.clone(),
        ));
        hunk_overlays.push((
            format!("wt/disjoint-a-{p}"),
            Some(format!("agent/b-{idx_a:03}")),
            hunk_a,
        ));
        let idx_b = whole_file_overlays.len();
        whole_file_overlays.push((
            format!("wt/disjoint-b-{p}"),
            Some(format!("agent/b-{idx_b:03}")),
            whole,
        ));
        hunk_overlays.push((
            format!("wt/disjoint-b-{p}"),
            Some(format!("agent/b-{idx_b:03}")),
            hunk_b,
        ));
        disjoint_pair_indices.push((idx_a, idx_b));
    }

    for p in 0..multihop_pairs {
        let leaf_nid = name_to_nid[&format!("leaf_{p}")];
        let entry_nid = name_to_nid[&format!("entry_{p}")];
        let mut bits_leaf = RoaringBitmap::new();
        bits_leaf.insert(leaf_nid);
        let mut bits_entry = RoaringBitmap::new();
        bits_entry.insert(entry_nid);

        let idx_l = whole_file_overlays.len();
        whole_file_overlays.push((
            format!("wt/leaf-{p}"),
            Some(format!("agent/b-{idx_l:03}")),
            bits_leaf.clone(),
        ));
        hunk_overlays.push((
            format!("wt/leaf-{p}"),
            Some(format!("agent/b-{idx_l:03}")),
            bits_leaf,
        ));
        let idx_e = whole_file_overlays.len();
        whole_file_overlays.push((
            format!("wt/entry-{p}"),
            Some(format!("agent/b-{idx_e:03}")),
            bits_entry.clone(),
        ));
        hunk_overlays.push((
            format!("wt/entry-{p}"),
            Some(format!("agent/b-{idx_e:03}")),
            bits_entry,
        ));
        multihop_pair_indices.push((idx_l, idx_e));
    }

    for k in 0..independent {
        let idx = whole_file_overlays.len();
        let bits = RoaringBitmap::new();
        whole_file_overlays.push((
            format!("wt/indep-{k}"),
            Some(format!("agent/b-{idx:03}")),
            bits.clone(),
        ));
        hunk_overlays.push((
            format!("wt/indep-{k}"),
            Some(format!("agent/b-{idx:03}")),
            bits,
        ));
    }

    let disk_before = dir_size_bytes(&canon);
    let (cpu_before, _) = process_cpu_and_rss();
    let cfg = MultiHopConfig::default();

    let mut base_samples = Vec::with_capacity(runs);
    let mut proto_samples = Vec::with_capacity(runs);
    let mut last_base_hits = BTreeSet::new();
    let mut last_proto_pairs = BTreeSet::new();

    // Interleaved min-of-5 runs.
    for _ in 0..runs {
        let t0 = Instant::now();
        last_base_hits = baseline_1hop_conflict_pairs(&whole_file_overlays, &csr);
        base_samples.push(t0.elapsed().as_secs_f64() * 1000.0);

        let t1 = Instant::now();
        let proto_hits =
            compute_semantic_conflicts_multihop(&hunk_overlays, &csr, &sym_table, &cfg, None)
                .expect("multihop run");
        proto_samples.push(t1.elapsed().as_secs_f64() * 1000.0);

        let mut wt_to_idx = BTreeMap::new();
        for (idx, (wt, _, _)) in hunk_overlays.iter().enumerate() {
            wt_to_idx.insert(wt.as_str(), idx);
        }
        last_proto_pairs = proto_hits
            .iter()
            .filter_map(|c| {
                let a = *wt_to_idx.get(c.worktree_a.as_str())?;
                let b = *wt_to_idx.get(c.worktree_b.as_str())?;
                Some((a.min(b), a.max(b)))
            })
            .collect();
    }

    let (cpu_after, peak_rss_mib) = process_cpu_and_rss();
    let disk_after = dir_size_bytes(&canon);

    let base_fp = disjoint_pair_indices
        .iter()
        .filter(|pair| last_base_hits.contains(pair))
        .count();
    let proto_fp = disjoint_pair_indices
        .iter()
        .filter(|pair| last_proto_pairs.contains(pair))
        .count();
    let base_tp = multihop_pair_indices
        .iter()
        .filter(|pair| last_base_hits.contains(pair))
        .count();
    let proto_tp = multihop_pair_indices
        .iter()
        .filter(|pair| last_proto_pairs.contains(pair))
        .count();

    let baseline_fp_pct = (base_fp as f64) * 100.0 / (disjoint_pairs as f64);
    let proto_fp_pct = (proto_fp as f64) * 100.0 / (disjoint_pairs as f64);
    let baseline_recall_pct = (base_tp as f64) * 100.0 / (multihop_pairs as f64);
    let proto_recall_pct = (proto_tp as f64) * 100.0 / (multihop_pairs as f64);

    ScaleResult {
        branches,
        disjoint_hunk_pairs: disjoint_pairs,
        multihop_pairs,
        baseline_fp_pct,
        proto_fp_pct,
        baseline_recall_pct,
        proto_recall_pct,
        recall_gain_pp: proto_recall_pct - baseline_recall_pct,
        baseline_latency: summarize(base_samples),
        proto_latency: summarize(proto_samples),
        cpu_delta_ms: (cpu_after - cpu_before).max(0.0),
        peak_rss_mib,
        disk_delta_kib: (disk_after.saturating_sub(disk_before) as f64) / 1024.0,
    }
}

fn main() {
    if let Err(err) = require_runtime_flag() {
        eprintln!("{err}");
        std::process::exit(2);
    }

    let args: Vec<String> = std::env::args().collect();
    let mut runs = 5usize;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--runs" && i + 1 < args.len() {
            runs = args[i + 1].parse().unwrap_or(5).max(5);
            i += 2;
        } else {
            i += 1;
        }
    }

    // Measure timing noise floor (`n = runs`).
    let mut noise_samples = Vec::with_capacity(runs);
    for _ in 0..runs {
        let t = Instant::now();
        std::hint::black_box(0u64);
        noise_samples.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let noise = summarize(noise_samples);

    let results: Vec<ScaleResult> = [10usize, 50, 100]
        .into_iter()
        .map(|b| run_scale_benchmark(b, runs))
        .collect();

    println!("### Timing Noise Floor (`n = {runs}` runs)");
    println!(
        "- Median: `{:.6} ms` | IQR: `{:.6} ms` | Min / Max: `{:.6} ms` / `{:.6} ms`\n",
        noise.median_ms, noise.iqr_ms, noise.min_ms, noise.max_ms
    );

    println!("| Branches | Disjoint-Hunk Pairs | Multi-Hop Pairs | Baseline FP | Proto FP | Baseline Recall (1-hop) | Proto Recall (k-hop) | Recall Gain (pp) | Baseline Median (ms) | Proto Min (ms) | Proto Median (ms) | Proto IQR (ms) | CPU Delta (ms) | Peak RSS (MiB) | Disk Delta (KiB) |");
    println!("| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |");
    for r in &results {
        println!(
            "| {} | {} | {} | {:.1}% | **{:.1}%** | {:.1}% | **{:.1}%** | **+{:.1} pp** | {:.3} | {:.3} | **{:.3}** | {:.3} | {:.2} | {:.1} | {:.1} |",
            r.branches,
            r.disjoint_hunk_pairs,
            r.multihop_pairs,
            r.baseline_fp_pct,
            r.proto_fp_pct,
            r.baseline_recall_pct,
            r.proto_recall_pct,
            r.recall_gain_pp,
            r.baseline_latency.median_ms,
            r.proto_latency.min_ms,
            r.proto_latency.median_ms,
            r.proto_latency.iqr_ms,
            r.cpu_delta_ms,
            r.peak_rss_mib,
            r.disk_delta_kib,
        );
    }
}
