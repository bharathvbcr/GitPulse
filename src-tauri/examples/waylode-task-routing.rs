// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reproducible Study 010 benchmark harness:
//! Blast-Radius-Aware Campaign DAG Partitioning & Deterministic Complexity Fan-Out.
//!
//! Usage:
//! ```bash
//! WAYLODE_RESEARCH_TASK_ROUTING=1 cargo run --manifest-path src-tauri/Cargo.toml \
//!   --no-default-features --features research-task-routing \
//!   --example waylode-task-routing -- --runs 5 --format markdown
//! ```

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::Instant;
use waylode_lib::campaigns::dag::{CampaignDag, CampaignNode, NodeRole, NodeStatus};
use waylode_lib::engine::research_task_routing::{
    footprints_overlap, partition_ready_nodes_by_blast_radius, predict_node_footprint,
    recommend_agent_bus_fanout, recommend_best_of_n_fanout, require_runtime_flag,
    BlastRadiusRoutingConfig, RepoComplexityMetrics,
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

/// Builds a realistic clustered campaign DAG with `branches` Author nodes:
/// 40% of nodes touch shared hotspots (clustered in arrival order, mimicking
/// multi-task sprints hitting shared core modules) while 60% touch disjoint modules.
fn build_clustered_dag(
    repo_path: &str,
    base_oid: &str,
    branches: usize,
    max_concurrency: usize,
) -> CampaignDag {
    let hotspot_count = (branches / 5).max(1);
    let mut nodes = Vec::with_capacity(branches);
    for i in 0..branches {
        let mut node = CampaignNode::new(
            format!("node-{i:03}"),
            format!("task-{i:03}"),
            vec![],
            if i % 2 == 0 { "claude" } else { "codex" },
            NodeRole::Author,
        );
        // Group consecutive tasks onto shared hotspots (2 tasks per hotspot) so
        // naive FIFO launches colliding pairs together, while disjoint modules
        // are available later in the queue.
        if i < hotspot_count * 2 {
            let hotspot = i / 2;
            node.lease_scopes = vec![format!("src/hotspot_{hotspot}.rs")];
        } else {
            node.lease_scopes = vec![format!("src/module_{i}.rs")];
        }
        nodes.push(node);
    }

    CampaignDag {
        id: format!("study010-b{branches}"),
        title: format!("Study 010 Benchmark ({branches} branches)"),
        repo_path: repo_path.to_string(),
        base_oid: base_oid.to_string(),
        max_concurrency,
        nodes,
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
    }
}

struct SimOutcome {
    conflicting_pairs: usize,
    total_time_to_merge: f64,
    waves: usize,
}

/// Simulates wave-by-wave DAG execution to merge.
/// Each wave executes concurrently (1.0 time unit); any conflicting concurrent
/// author pair adds a 0.5-unit merge-conflict resolution penalty to that wave.
fn simulate_dag(
    initial_dag: &CampaignDag,
    blast_aware: bool,
    cfg: &BlastRadiusRoutingConfig,
) -> SimOutcome {
    let mut dag = initial_dag.clone();
    let footprints: BTreeMap<String, _> = dag
        .nodes
        .iter()
        .map(|n| (n.id.clone(), predict_node_footprint(n, None, None, cfg)))
        .collect();

    let mut conflicting_pairs = 0usize;
    let mut total_time = 0.0f64;
    let mut waves = 0usize;
    let mut tick = 2_000u64;

    loop {
        let next_batch: Vec<String> = if blast_aware {
            partition_ready_nodes_by_blast_radius(&dag, None, None, cfg)
                .expect("blast-radius schedule")
                .selected_cohort
        } else {
            let status_by_id: BTreeMap<&str, NodeStatus> = dag
                .nodes
                .iter()
                .map(|n| (n.id.as_str(), n.status))
                .collect();
            let mut ready = Vec::new();
            for node in &dag.nodes {
                if node.status != NodeStatus::Pending {
                    continue;
                }
                let deps_ok = node
                    .depends_on
                    .iter()
                    .all(|d| status_by_id.get(d.as_str()) == Some(&NodeStatus::Passed));
                if deps_ok {
                    ready.push(node.id.clone());
                    if ready.len() >= dag.max_concurrency {
                        break;
                    }
                }
            }
            ready
        };
        if next_batch.is_empty() {
            break;
        }
        waves += 1;

        // Count concurrent blast-radius collisions inside the launched wave.
        let mut wave_conflicts = 0usize;
        for a in 0..next_batch.len() {
            for b in (a + 1)..next_batch.len() {
                let (hit, _, _) =
                    footprints_overlap(&footprints[&next_batch[a]], &footprints[&next_batch[b]]);
                if hit {
                    wave_conflicts += 1;
                }
            }
        }
        conflicting_pairs += wave_conflicts;
        total_time += 1.0 + (wave_conflicts as f64) * 0.5;

        for nid in &next_batch {
            if let Some(node) = dag.nodes.iter_mut().find(|n| n.id == *nid) {
                node.status = NodeStatus::Passed;
                node.finished_at_ms = Some(tick);
            }
            tick += 10;
        }
    }

    SimOutcome {
        conflicting_pairs,
        total_time_to_merge: total_time,
        waves,
    }
}

struct ScaleResult {
    branches: usize,
    max_concurrency: usize,
    fifo_conflicts: usize,
    routed_conflicts: usize,
    conflict_reduction_pct: f64,
    fifo_ttm: f64,
    routed_ttm: f64,
    ttm_delta_pct: f64,
    fifo_latency: BenchStats,
    routed_latency: BenchStats,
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
    fs::write(repo.join("src/lib.rs"), "pub fn root() {}\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-q", "-m", "seed"]);
    let base_oid = git(repo, &["rev-parse", "HEAD"]);
    for i in 0..branches {
        git(repo, &["branch", &format!("agent/b-{i:03}")]);
    }
    let repo_str = repo.to_string_lossy().into_owned();
    let view = waylode_lib::repository_trust::inspect(&repo_str).expect("inspect");
    waylode_lib::repository_trust::grant(&repo_str, &view.identity, true).expect("trust");

    let max_concurrency = match branches {
        0..=15 => 4,
        16..=60 => 8,
        _ => 10,
    };
    let dag = build_clustered_dag(&repo_str, &base_oid, branches, max_concurrency);
    let cfg = BlastRadiusRoutingConfig::default();

    let disk_before = dir_size_bytes(repo);
    let (cpu_before, _) = process_cpu_and_rss();

    let mut fifo_samples = Vec::with_capacity(runs);
    let mut routed_samples = Vec::with_capacity(runs);
    let mut last_fifo = SimOutcome {
        conflicting_pairs: 0,
        total_time_to_merge: 0.0,
        waves: 0,
    };
    let mut last_routed = SimOutcome {
        conflicting_pairs: 0,
        total_time_to_merge: 0.0,
        waves: 0,
    };

    // Interleaved min-of-5 runs.
    for _ in 0..runs {
        let t0 = Instant::now();
        last_fifo = simulate_dag(&dag, false, &cfg);
        fifo_samples.push(t0.elapsed().as_secs_f64() * 1000.0);

        let t1 = Instant::now();
        last_routed = simulate_dag(&dag, true, &cfg);
        routed_samples.push(t1.elapsed().as_secs_f64() * 1000.0);
    }

    // Exercise deterministic adaptive fan-out recommendations (zero LLM spend).
    let labels: Vec<String> = (1..=8).map(|i| format!("cand-{i}")).collect();
    let _ = recommend_best_of_n_fanout(
        &RepoComplexityMetrics {
            touched_files_count: 3,
            predicted_blast_nodes: 8,
            cross_module_count: 2,
            recent_churn_commits: 2,
            prompt_chars: 400,
        },
        &labels,
    )
    .expect("race fanout");
    let _ = recommend_agent_bus_fanout(
        &RepoComplexityMetrics {
            touched_files_count: 1,
            predicted_blast_nodes: 2,
            cross_module_count: 1,
            recent_churn_commits: 0,
            prompt_chars: 100,
        },
        16,
    )
    .expect("bus fanout");

    let (cpu_after, peak_rss_mib) = process_cpu_and_rss();
    let disk_after = dir_size_bytes(repo);

    let conflict_reduction_pct = if last_fifo.conflicting_pairs == 0 {
        0.0
    } else {
        ((last_fifo.conflicting_pairs as f64 - last_routed.conflicting_pairs as f64)
            / (last_fifo.conflicting_pairs as f64))
            * 100.0
    };
    let ttm_delta_pct = if last_fifo.total_time_to_merge == 0.0 {
        0.0
    } else {
        ((last_routed.total_time_to_merge - last_fifo.total_time_to_merge)
            / last_fifo.total_time_to_merge)
            * 100.0
    };

    let _ = (last_fifo.waves, last_routed.waves);

    ScaleResult {
        branches,
        max_concurrency,
        fifo_conflicts: last_fifo.conflicting_pairs,
        routed_conflicts: last_routed.conflicting_pairs,
        conflict_reduction_pct,
        fifo_ttm: last_fifo.total_time_to_merge,
        routed_ttm: last_routed.total_time_to_merge,
        ttm_delta_pct,
        fifo_latency: summarize(fifo_samples),
        routed_latency: summarize(routed_samples),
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

    println!("| Branches | Concurrency | FIFO Conflicts | Routed Conflicts | Conflict Reduction | FIFO TTM (units) | Routed TTM (units) | TTM Delta | FIFO Median (ms) | Routed Min (ms) | Routed Median (ms) | Routed IQR (ms) | CPU Delta (ms) | Peak RSS (MiB) | Disk Delta (KiB) |");
    println!("| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |");
    for r in &results {
        println!(
            "| {} | {} | {} | **{}** | **{:.1}%** | {:.1} | **{:.1}** | **{:.1}%** | {:.3} | {:.3} | **{:.3}** | {:.3} | {:.2} | {:.1} | {:.1} |",
            r.branches,
            r.max_concurrency,
            r.fifo_conflicts,
            r.routed_conflicts,
            r.conflict_reduction_pct,
            r.fifo_ttm,
            r.routed_ttm,
            r.ttm_delta_pct,
            r.fifo_latency.median_ms,
            r.routed_latency.min_ms,
            r.routed_latency.median_ms,
            r.routed_latency.iqr_ms,
            r.cpu_delta_ms,
            r.peak_rss_mib,
            r.disk_delta_kib,
        );
    }
}
