//! Repeated-run benchmark comparing Flat `LaneSolver`, Pure Topological Coarsening,
//! and DevMap / Directory Module-Aware Hierarchical Clustering across real repositories
//! (GitPulse, Manvi, DevCouncil).
//!
//! Run with:
//! ```sh
//! WAYLODE_RESEARCH_GRAPH_COARSENING=1 cargo bench \
//!   --manifest-path src-tauri/Cargo.toml \
//!   --no-default-features \
//!   --features research-graph-coarsening \
//!   --bench graph_coarsening
//! ```

use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;
use waylode_lib::graph::coarsening::{
    is_research_coarsening_enabled, peak_lanes_of, CoarseningHierarchy, CoarseningMode,
    CommitMetadataCache, CutMetrics, ModuleResolver, DEFAULT_MIN_COHERENCE,
    RESEARCH_GRAPH_COARSENING_ENV,
};
use waylode_lib::graph::{LaneSolver, MainlineHint, RawCommitNode};
use waylode_lib::procguard::LockedSpawn;

const WINDOW_LIMIT: usize = 5_000;
const BENCH_SAMPLES: usize = 12;
const BENCH_WARMUP: usize = 2;
const LANE_WIDTH_PX: u32 = 30;

#[derive(Debug, Clone, Serialize)]
struct TimingStats {
    n: usize,
    min_ms: f64,
    p25_ms: f64,
    p50_ms: f64,
    p75_ms: f64,
    p95_ms: f64,
    max_ms: f64,
    iqr_ms: f64,
    noise_floor_pct: f64,
}

impl TimingStats {
    fn from_samples(mut ms: Vec<f64>) -> Self {
        assert!(!ms.is_empty(), "TimingStats requires at least one sample");
        ms.sort_by(|a, b| a.total_cmp(b));
        let p = |q: f64| -> f64 {
            let idx = ((ms.len() - 1) as f64 * q).round() as usize;
            ms[idx.min(ms.len() - 1)]
        };
        let p25 = p(0.25);
        let p50 = p(0.50);
        let p75 = p(0.75);
        let iqr = (p75 - p25).max(0.0);
        let noise_floor_pct = if p50 > 0.0 { (iqr / p50) * 100.0 } else { 0.0 };
        Self {
            n: ms.len(),
            min_ms: ms[0],
            p25_ms: p25,
            p50_ms: p50,
            p75_ms: p75,
            p95_ms: p(0.95),
            max_ms: *ms.last().unwrap(),
            iqr_ms: iqr,
            noise_floor_pct,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct RepoBenchReport {
    repo_name: String,
    repo_path: String,
    commit_count: usize,
    merge_count: usize,
    cold_meta: TimingStats,
    cold_meta_per_5k_p50_ms: f64,
    warm_meta: TimingStats,
    metadata_cache_bytes: usize,
    flat_solve: TimingStats,
    flat_peak_lanes: u32,
    flat_width_px: u32,
    topo_build: TimingStats,
    topo_l3_solve: TimingStats,
    topo_levels: [CutMetrics; 4],
    module_build: TimingStats,
    module_l3_solve: TimingStats,
    module_levels: [CutMetrics; 4],
    steerable_open: TimingStats,
    steerable_close: TimingStats,
}

fn measure<F: FnMut()>(samples: usize, warmup: usize, mut f: F) -> TimingStats {
    for _ in 0..warmup {
        f();
    }
    let mut times = Vec::with_capacity(samples);
    for _ in 0..samples {
        let t0 = Instant::now();
        f();
        times.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    TimingStats::from_samples(times)
}

fn load_commits_from_repo(repo_path: &Path, limit: usize) -> Result<Vec<RawCommitNode>, String> {
    let output = Command::new("git")
        .current_dir(repo_path)
        .args([
            "log",
            "--all",
            "--topo-order",
            &format!("-n{limit}"),
            "--format=format:%H%x01%P%x01%ct%x01%an%x01%ae%x01%s%x00",
        ])
        .output_locked()
        .map_err(|e| format!("failed to run git log on {}: {e}", repo_path.display()))?;

    if !output.status.success() {
        return Err(format!(
            "git log failed on {}: {}",
            repo_path.display(),
            String::from_utf8_lossy(&output.stderr)
        ));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut commits = Vec::new();
    for record in stdout.split('\0') {
        let record = record.trim_matches('\n');
        if record.is_empty() {
            continue;
        }
        let mut fields = record.splitn(6, '\x01');
        let id = fields.next().unwrap_or("").trim().to_string();
        if id.is_empty() {
            continue;
        }
        let parents_raw = fields.next().unwrap_or("").trim();
        let parent_ids: Vec<String> = if parents_raw.is_empty() {
            Vec::new()
        } else {
            parents_raw.split_whitespace().map(String::from).collect()
        };
        let timestamp: i64 = fields.next().unwrap_or("0").trim().parse().unwrap_or(0);
        let author_name = fields.next().unwrap_or("").to_string();
        let author_email = fields.next().unwrap_or("").to_string();
        let summary = fields.next().unwrap_or("").to_string();
        commits.push(RawCommitNode {
            id,
            parent_ids,
            timestamp,
            author_name,
            author_email,
            summary,
        });
    }
    Ok(commits)
}

fn resolve_mainline_tip(repo_path: &Path) -> MainlineHint {
    for candidate in ["refs/heads/main", "refs/remotes/origin/main", "HEAD"] {
        if let Ok(out) = Command::new("git")
            .current_dir(repo_path)
            .args(["rev-parse", "--verify", candidate])
            .output_locked()
        {
            if out.status.success() {
                let oid = String::from_utf8_lossy(&out.stdout).trim().to_string();
                if !oid.is_empty() {
                    return MainlineHint {
                        branch_tips: vec![oid],
                        fallback_tip: None,
                    };
                }
            }
        }
    }
    MainlineHint::default()
}

fn bench_repo(name: &str, repo_path: &Path) -> RepoBenchReport {
    let commits = load_commits_from_repo(repo_path, WINDOW_LIMIT)
        .unwrap_or_else(|e| panic!("failed to load {name}: {e}"));
    let merge_count = commits.iter().filter(|c| c.parent_ids.len() > 1).count();
    let hint = resolve_mainline_tip(repo_path);
    let resolver = ModuleResolver::new();

    // 1. Cold metadata extraction (empty cache every sample).
    let mut cold_cache = CommitMetadataCache::new();
    let cold_meta = measure(BENCH_SAMPLES, 1, || {
        cold_cache.clear();
        let (metas, _) = cold_cache
            .extract_for_commits(repo_path, &commits, &resolver)
            .expect("cold metadata extraction");
        std::hint::black_box(metas.len());
    });
    let cold_meta_per_5k_p50_ms = if commits.is_empty() {
        0.0
    } else {
        cold_meta.p50_ms * (5_000.0 / commits.len() as f64)
    };

    // Populate warm cache once and benchmark warm hits.
    let (metas, meta_stats) = cold_cache
        .extract_for_commits(repo_path, &commits, &resolver)
        .expect("warm metadata extraction");
    let warm_meta = measure(BENCH_SAMPLES, BENCH_WARMUP, || {
        let (m, stats) = cold_cache
            .extract_for_commits(repo_path, &commits, &resolver)
            .expect("warm hit");
        assert_eq!(stats.cold_fetched, 0);
        std::hint::black_box(m.len());
    });

    // 2. Flat LaneSolver baseline.
    let mut flat_rows = Vec::new();
    let flat_solve = measure(BENCH_SAMPLES, BENCH_WARMUP, || {
        let mut solver = LaneSolver::new(12);
        flat_rows = solver.solve_with_mainline(&commits, &hint);
        std::hint::black_box(flat_rows.len());
    });
    let flat_peak_lanes = peak_lanes_of(&flat_rows);

    // 3. Pure topological coarsening.
    let mut topo_h =
        CoarseningHierarchy::build(&commits, Some(&metas), CoarseningMode::PureTopological);
    let topo_build = measure(BENCH_SAMPLES, BENCH_WARMUP, || {
        topo_h =
            CoarseningHierarchy::build(&commits, Some(&metas), CoarseningMode::PureTopological);
        std::hint::black_box(topo_h.metanodes.len());
    });
    let topo_levels: [CutMetrics; 4] = std::array::from_fn(|lvl| {
        let cut = topo_h.cut_at_level(lvl as u8);
        topo_h
            .verify_invariants(&cut)
            .unwrap_or_else(|e| panic!("{name} topo L{lvl} invariant failed: {e}"));
        topo_h.compute_metrics(&cut, &flat_rows, &hint)
    });
    let topo_l3_cut = topo_h.cut_at_level(3);
    let topo_l3_solve = measure(BENCH_SAMPLES, BENCH_WARMUP, || {
        let proj = topo_h.project(&topo_l3_cut);
        let raw = proj.to_raw_commit_nodes();
        let mut solver = LaneSolver::new(12);
        let rows = solver.solve_with_mainline(&raw, &hint);
        std::hint::black_box(rows.len());
    });

    // 4. Module-aware hierarchical clustering.
    let mode = CoarseningMode::ModuleAware {
        min_coherence: DEFAULT_MIN_COHERENCE,
    };
    let mut mod_h = CoarseningHierarchy::build(&commits, Some(&metas), mode);
    let module_build = measure(BENCH_SAMPLES, BENCH_WARMUP, || {
        mod_h = CoarseningHierarchy::build(&commits, Some(&metas), mode);
        std::hint::black_box(mod_h.metanodes.len());
    });
    let module_levels: [CutMetrics; 4] = std::array::from_fn(|lvl| {
        let cut = mod_h.cut_at_level(lvl as u8);
        mod_h
            .verify_invariants(&cut)
            .unwrap_or_else(|e| panic!("{name} module L{lvl} invariant failed: {e}"));
        mod_h.compute_metrics(&cut, &flat_rows, &hint)
    });
    let mod_l3_cut = mod_h.cut_at_level(3);
    let module_l3_solve = measure(BENCH_SAMPLES, BENCH_WARMUP, || {
        let proj = mod_h.project(&mod_l3_cut);
        let raw = proj.to_raw_commit_nodes();
        let mut solver = LaneSolver::new(12);
        let rows = solver.solve_with_mainline(&raw, &hint);
        std::hint::black_box(rows.len());
    });

    // 5. Steerable open/close latency (full interactive round-trip: open/close + project + LaneSolver).
    let target_metanode = mod_l3_cut
        .active
        .iter()
        .copied()
        .filter(|&id| !mod_h.metanodes[id].children.is_empty())
        .max_by_key(|&id| mod_h.metanodes[id].commit_count)
        .expect("at least one expandable metanode at L3");

    let steerable_open = measure(BENCH_SAMPLES, BENCH_WARMUP, || {
        let mut cut = mod_l3_cut.clone();
        mod_h
            .open_metanode(&mut cut, target_metanode)
            .expect("open");
        let proj = mod_h.project(&cut);
        let raw = proj.to_raw_commit_nodes();
        let mut solver = LaneSolver::new(12);
        let rows = solver.solve_with_mainline(&raw, &hint);
        std::hint::black_box(rows.len());
    });

    let mut opened_cut = mod_l3_cut.clone();
    mod_h
        .open_metanode(&mut opened_cut, target_metanode)
        .expect("prepare opened cut");
    mod_h
        .verify_invariants(&opened_cut)
        .expect("opened cut invariants");

    let steerable_close = measure(BENCH_SAMPLES, BENCH_WARMUP, || {
        let mut cut = opened_cut.clone();
        mod_h
            .close_metanode(&mut cut, target_metanode)
            .expect("close");
        let proj = mod_h.project(&cut);
        let raw = proj.to_raw_commit_nodes();
        let mut solver = LaneSolver::new(12);
        let rows = solver.solve_with_mainline(&raw, &hint);
        std::hint::black_box(rows.len());
    });

    RepoBenchReport {
        repo_name: name.to_string(),
        repo_path: repo_path.display().to_string(),
        commit_count: commits.len(),
        merge_count,
        cold_meta,
        cold_meta_per_5k_p50_ms,
        warm_meta,
        metadata_cache_bytes: meta_stats.estimated_cache_bytes,
        flat_solve,
        flat_peak_lanes,
        flat_width_px: flat_peak_lanes * LANE_WIDTH_PX,
        topo_build,
        topo_l3_solve,
        topo_levels,
        module_build,
        module_l3_solve,
        module_levels,
        steerable_open,
        steerable_close,
    }
}

fn main() {
    if !is_research_coarsening_enabled() {
        eprintln!(
            "Skipping graph_coarsening benchmark: set {RESEARCH_GRAPH_COARSENING_ENV}=1 to run."
        );
        return;
    }

    let candidates: Vec<(&str, PathBuf)> = vec![
        ("GitPulse", PathBuf::from("/app/GitPulse")),
        ("Manvi", PathBuf::from("/app/Manvi")),
        ("DevCouncil", PathBuf::from("/app/DevCouncil")),
    ];

    let mut reports = Vec::new();
    for (name, path) in candidates {
        if path.join(".git").exists() {
            eprintln!("Benchmarking {name} ({}) ...", path.display());
            reports.push(bench_repo(name, &path));
        } else {
            eprintln!("Skipping {name}: {} not found", path.display());
        }
    }

    println!("\n=== Graph Coarsening Benchmark Summary (n = {BENCH_SAMPLES}, warmup = {BENCH_WARMUP}) ===\n");
    for r in &reports {
        let tl3 = &r.topo_levels[3];
        let ml3 = &r.module_levels[3];
        println!(
            "## {} ({} commits, {} merges)\n\
             - Cold metadata: p50={:.2} ms (norm/5k={:.2} ms), p95={:.2} ms, IQR={:.2} ms ({:.1}%)\n\
             - Warm metadata: p50={:.3} ms, p95={:.3} ms, cache={:.2} MB\n\
             - Flat LaneSolver: p50={:.2} ms (IQR={:.2} ms), rows={}, peak_lanes={} ({} px)\n\
             - Pure Topo L3: build p50={:.2} ms, solve p50={:.2} ms, rows={} (-{:.1}%), lanes={} (-{:.1}%), file_coh={:.3}, cluster_coh={:.3}, mem={:.2} MB\n\
             - Module-Aware L3: build p50={:.2} ms, solve p50={:.2} ms, rows={} (-{:.1}%), lanes={} (-{:.1}%), file_coh={:.3}, cluster_coh={:.3}, commit_coh={:.3}, mem={:.2} MB\n\
             - Steerable cut: open p50={:.2} ms (p95={:.2} ms), close p50={:.2} ms (p95={:.2} ms)\n",
            r.repo_name,
            r.commit_count,
            r.merge_count,
            r.cold_meta.p50_ms,
            r.cold_meta_per_5k_p50_ms,
            r.cold_meta.p95_ms,
            r.cold_meta.iqr_ms,
            r.cold_meta.noise_floor_pct,
            r.warm_meta.p50_ms,
            r.warm_meta.p95_ms,
            r.metadata_cache_bytes as f64 / (1024.0 * 1024.0),
            r.flat_solve.p50_ms,
            r.flat_solve.iqr_ms,
            r.commit_count,
            r.flat_peak_lanes,
            r.flat_width_px,
            r.topo_build.p50_ms,
            r.topo_l3_solve.p50_ms,
            tl3.visible_nodes,
            tl3.node_reduction_pct,
            tl3.cut_peak_lanes,
            tl3.lane_reduction_pct,
            tl3.weighted_file_coherence,
            tl3.cluster_only_file_coherence,
            tl3.hierarchy_memory_bytes as f64 / (1024.0 * 1024.0),
            r.module_build.p50_ms,
            r.module_l3_solve.p50_ms,
            ml3.visible_nodes,
            ml3.node_reduction_pct,
            ml3.cut_peak_lanes,
            ml3.lane_reduction_pct,
            ml3.weighted_file_coherence,
            ml3.cluster_only_file_coherence,
            ml3.weighted_commit_coherence,
            ml3.hierarchy_memory_bytes as f64 / (1024.0 * 1024.0),
            r.steerable_open.p50_ms,
            r.steerable_open.p95_ms,
            r.steerable_close.p50_ms,
            r.steerable_close.p95_ms,
        );
    }

    let json_path = std::env::var("WAYLODE_COARSENING_BENCH_JSON")
        .unwrap_or_else(|_| "/tmp/graph_coarsening_bench.json".to_string());
    let json = serde_json::to_string_pretty(&reports).expect("serialize benchmark json");
    std::fs::write(&json_path, json).expect("write benchmark json");
    eprintln!("Wrote JSON benchmark report to {json_path}");
}
