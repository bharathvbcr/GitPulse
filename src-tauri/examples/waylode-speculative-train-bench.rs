// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Reproducible Study 009 benchmark harness:
//! Speculative Merge Train Config, Load Governor, and Quarantine Isolation.
//!
//! Runs interleaved min-of-N trials comparing the linear landing baseline
//! (`speculative_train_enabled = false`) against opt-in speculative merge-train
//! pipelining (`speculative_train_enabled = true, speculative_train_depth = 2`)
//! configured through trusted `.waylode/ci.toml` at 10, 50, and 100 concurrent
//! branches in isolated temporary Git repositories.
//!
//! Usage:
//! ```bash
//! cargo run --manifest-path src-tauri/Cargo.toml --no-default-features \
//!   --example waylode-speculative-train-bench -- --runs 5 --format markdown
//! ```

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};
use waylode_lib::engine::land_queue::{LandError, LandQueueConfig, LandQueueRegistry, LandRequest};
use waylode_lib::procguard::LockedSpawn;

struct BenchStats {
    min_ms: f64,
    median_ms: f64,
    iqr_ms: f64,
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
        min_ms: samples[0],
        median_ms: median,
        iqr_ms: (q3 - q1).max(0.0),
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

fn dir_size_bytes(path: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total = total.saturating_add(dir_size_bytes(&p));
        } else if let Ok(meta) = entry.metadata() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

#[cfg(unix)]
fn process_cpu_ms_and_rss_mib() -> (f64, f64) {
    let mut self_u = unsafe { std::mem::zeroed::<libc::rusage>() };
    let mut child_u = unsafe { std::mem::zeroed::<libc::rusage>() };
    let _ = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut self_u) };
    let _ = unsafe { libc::getrusage(libc::RUSAGE_CHILDREN, &mut child_u) };
    let ms = |u: &libc::rusage| {
        (u.ru_utime.tv_sec as f64) * 1000.0
            + (u.ru_utime.tv_usec as f64) / 1000.0
            + (u.ru_stime.tv_sec as f64) * 1000.0
            + (u.ru_stime.tv_usec as f64) / 1000.0
    };
    #[cfg(target_os = "macos")]
    let rss_mib = (self_u.ru_maxrss as f64) / (1024.0 * 1024.0);
    #[cfg(not(target_os = "macos"))]
    let rss_mib = (self_u.ru_maxrss as f64) / 1024.0;
    (ms(&self_u) + ms(&child_u), rss_mib)
}

#[cfg(not(unix))]
fn process_cpu_ms_and_rss_mib() -> (f64, f64) {
    (0.0, 0.0)
}

struct TrialOutcome {
    wall_ms: f64,
    cpu_delta_ms: f64,
    peak_rss_mib: f64,
    odb_bytes: u64,
    landed: usize,
    lost_or_conflicted: usize,
    train_hits: usize,
    train_invalidations: usize,
}

fn setup_repo(
    branches: usize,
    speculative_enabled: bool,
    verify_sleep_ms: u64,
) -> (tempfile::TempDir, Vec<(String, String)>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.name", "Waylode Bench"]);
    git(repo, &["config", "user.email", "bench@waylode.dev"]);
    git(repo, &["config", "core.hooksPath", ".git/hooks"]);
    std::fs::create_dir_all(repo.join(".waylode")).unwrap();
    let sleep_secs = format!("{:.3}", (verify_sleep_ms as f64) / 1000.0);
    let ci_toml = format!(
        "[land_queue]\n\
         speculative_train_enabled = {speculative_enabled}\n\
         speculative_train_depth = 2\n\
         speculative_lookahead = {speculative_enabled}\n\
         \n\
         [[steps]]\n\
         name = \"verify\"\n\
         program = \"make\"\n\
         args = [\"verify\"]\n"
    );
    std::fs::write(repo.join(".waylode/ci.toml"), ci_toml).unwrap();
    std::fs::write(
        repo.join("Makefile"),
        format!(".PHONY: verify\nverify:\n\t@sleep {sleep_secs}\n"),
    )
    .unwrap();
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "initial"]);

    let preview =
        waylode_lib::repository_trust::inspect(repo.to_str().unwrap()).expect("inspect trust");
    waylode_lib::repository_trust::grant(repo.to_str().unwrap(), &preview.identity, true)
        .expect("grant trust");

    let base_oid = git(repo, &["rev-parse", "refs/heads/main"]);
    let base_tree = git(repo, &["rev-parse", "refs/heads/main^{tree}"]);

    // Create N disjoint branch commits using git plumbing so setup is fast even at 100 branches.
    let mut created = Vec::with_capacity(branches);
    for i in 0..branches {
        let branch = format!("agent/lane-{i:03}");
        let file_name = format!("lane_{i:03}.txt");
        let blob_out = Command::new("git")
            .current_dir(repo)
            .args(["hash-object", "-w", "--stdin"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn_locked()
            .expect("spawn hash-object");
        {
            use std::io::Write;
            let mut stdin = blob_out.stdin.as_ref().unwrap();
            writeln!(stdin, "branch {i} change").unwrap();
        }
        let blob_res = blob_out.wait_with_output().expect("wait hash-object");
        assert!(blob_res.status.success());
        let blob_oid = String::from_utf8_lossy(&blob_res.stdout).trim().to_string();

        let ls_base = git(repo, &["ls-tree", &base_tree]);
        let tree_input = format!("{ls_base}\n100644 blob {blob_oid}\t{file_name}\n");
        let mut mktree = Command::new("git")
            .current_dir(repo)
            .args(["mktree"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn_locked()
            .expect("spawn mktree");
        {
            use std::io::Write;
            mktree
                .stdin
                .as_mut()
                .unwrap()
                .write_all(tree_input.as_bytes())
                .unwrap();
        }
        let mktree_res = mktree.wait_with_output().expect("wait mktree");
        assert!(mktree_res.status.success());
        let tree_oid = String::from_utf8_lossy(&mktree_res.stdout)
            .trim()
            .to_string();

        let commit_oid = git(
            repo,
            &[
                "commit-tree",
                &tree_oid,
                "-p",
                &base_oid,
                "-m",
                &format!("lane {i}"),
            ],
        );
        git(
            repo,
            &["update-ref", &format!("refs/heads/{branch}"), &commit_oid],
        );
        created.push((branch, commit_oid));
    }

    (dir, created)
}

fn run_trial(branches: usize, speculative_enabled: bool, verify_sleep_ms: u64) -> TrialOutcome {
    let (dir, branch_commits) = setup_repo(branches, speculative_enabled, verify_sleep_ms);
    let repo = dir.path().to_path_buf();

    let batch_cap = match branches {
        b if b <= 10 => 5,
        b if b <= 50 => 16,
        _ => 25,
    };
    let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig {
        window: Duration::from_millis(10),
        initial_max_size: batch_cap,
        hard_cap: batch_cap,
        target_latency: Duration::ZERO,
        scratch_pool_capacity: 2,
        speculative_train_enabled: speculative_enabled,
        speculative_train_depth: if speculative_enabled { 2 } else { 1 },
        speculative_lookahead: speculative_enabled,
        ..LandQueueConfig::default()
    }));

    let (cpu_before, _) = process_cpu_ms_and_rss_mib();
    let start = Instant::now();

    let requests: Vec<LandRequest> = branch_commits
        .into_iter()
        .map(|(branch, oid)| LandRequest::new(&repo, branch, "main", oid))
        .collect();
    let outcomes = registry.submit_batch(requests);

    let wall_ms = start.elapsed().as_secs_f64() * 1000.0;
    let (cpu_after, peak_rss_mib) = process_cpu_ms_and_rss_mib();
    let odb_bytes = dir_size_bytes(&repo.join(".git").join("objects"));

    let mut landed = 0usize;
    let mut lost_or_conflicted = 0usize;
    let mut train_hits = 0usize;
    let mut train_invalidations = 0usize;
    for outcome in outcomes {
        match outcome {
            Ok(ok) => {
                landed += 1;
                train_hits += ok.telemetry.speculative_train_hits;
                train_invalidations += ok.telemetry.train_invalidations;
            }
            Err(LandError::Conflict { .. }) => lost_or_conflicted += 1,
            // Not a result of the train: a gate that refuses the landing, say.
            // Counting it would report a trial that measured nothing.
            Err(e) => panic!(
                "branches={branches} spec={speculative_enabled}: this trial measured nothing, \
                 a landing did not run: {e}"
            ),
        }
    }

    TrialOutcome {
        wall_ms,
        cpu_delta_ms: (cpu_after - cpu_before).max(0.0),
        peak_rss_mib,
        odb_bytes,
        landed,
        lost_or_conflicted,
        train_hits,
        train_invalidations,
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();

    // Child mode: execute one isolated trial in a clean process with a fresh
    // SpawnGate token bucket and isolated XDG_CONFIG_HOME, printing one JSON line.
    if args.get(1).map(String::as_str) == Some("--single-trial") {
        let branches: usize = args[2].parse().expect("branches");
        let speculative_enabled = args[3] == "1";
        let verify_sleep_ms: u64 = args[4].parse().expect("verify_ms");
        let xdg_dir = tempfile::tempdir().expect("temp xdg");
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", xdg_dir.path());
        }
        let t = run_trial(branches, speculative_enabled, verify_sleep_ms);
        println!(
            "{{\"wall_ms\":{:.3},\"cpu_delta_ms\":{:.3},\"peak_rss_mib\":{:.3},\"odb_bytes\":{},\"landed\":{},\"lost_or_conflicted\":{},\"train_hits\":{},\"train_invalidations\":{}}}",
            t.wall_ms,
            t.cpu_delta_ms,
            t.peak_rss_mib,
            t.odb_bytes,
            t.landed,
            t.lost_or_conflicted,
            t.train_hits,
            t.train_invalidations
        );
        return;
    }

    let mut runs: usize = 5;
    let mut verify_sleep_ms: u64 = 500;
    let mut scales: Vec<usize> = vec![10, 50, 100];
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--runs" => {
                i += 1;
                runs = args[i].parse().expect("--runs usize");
            }
            "--verify-ms" => {
                i += 1;
                verify_sleep_ms = args[i].parse().expect("--verify-ms u64");
            }
            "--branches" => {
                i += 1;
                scales = args[i]
                    .split(',')
                    .map(|s| s.trim().parse::<usize>().expect("branch count"))
                    .collect();
            }
            "--format" => {
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }

    let exe = std::env::current_exe().expect("current_exe");
    let run_isolated = |branches: usize, speculative: bool| -> TrialOutcome {
        let out = Command::new(&exe)
            .args([
                "--single-trial",
                &branches.to_string(),
                if speculative { "1" } else { "0" },
                &verify_sleep_ms.to_string(),
            ])
            .output_locked()
            .expect("spawn child trial");
        assert!(
            out.status.success(),
            "child trial failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let line = String::from_utf8_lossy(&out.stdout);
        let v: serde_json::Value =
            serde_json::from_str(line.trim()).expect("parse child trial json");
        TrialOutcome {
            wall_ms: v["wall_ms"].as_f64().unwrap(),
            cpu_delta_ms: v["cpu_delta_ms"].as_f64().unwrap(),
            peak_rss_mib: v["peak_rss_mib"].as_f64().unwrap(),
            odb_bytes: v["odb_bytes"].as_u64().unwrap(),
            landed: v["landed"].as_u64().unwrap() as usize,
            lost_or_conflicted: v["lost_or_conflicted"].as_u64().unwrap() as usize,
            train_hits: v["train_hits"].as_u64().unwrap() as usize,
            train_invalidations: v["train_invalidations"].as_u64().unwrap() as usize,
        }
    };

    // Measure timer noise floor (n = runs * 5).
    let mut noise_samples = Vec::with_capacity(runs * 5);
    for _ in 0..(runs * 5) {
        let t = Instant::now();
        std::hint::black_box(t.elapsed());
        noise_samples.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    let timer_noise = summarize(noise_samples);
    println!(
        "Timer noise floor: min={:.6} ms, median={:.6} ms, IQR={:.6} ms, max={:.6} ms (verify_ms={verify_sleep_ms}, runs={runs})",
        timer_noise.min_ms, timer_noise.median_ms, timer_noise.iqr_ms, timer_noise.max_ms
    );
    println!();
    println!(
        "| Branches | Baseline Min (ms) | Baseline Median (ms) | Baseline IQR (ms) | Spec Train Min (ms) | Spec Train Median (ms) | Speedup (Min) | Delta vs IQR | Train Hits | Invalidations | Lost/Conflicted | Baseline CPU (ms) | Spec CPU (ms) | Peak RSS (MiB) | Baseline ODB (KiB) | Spec ODB (KiB) |"
    );
    println!(
        "| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |"
    );

    for branches in scales {
        let mut base_wall = Vec::with_capacity(runs);
        let mut spec_wall = Vec::with_capacity(runs);
        let mut base_cpu = Vec::with_capacity(runs);
        let mut spec_cpu = Vec::with_capacity(runs);
        let mut base_odb = Vec::with_capacity(runs);
        let mut spec_odb = Vec::with_capacity(runs);
        let mut peak_rss = 0.0f64;
        let mut total_hits = 0usize;
        let mut total_invalidations = 0usize;
        let mut total_lost = 0usize;

        for round in 0..runs {
            // Interleave execution order across rounds to cancel host drift.
            let (base, spec) = if round % 2 == 0 {
                let b = run_isolated(branches, false);
                let s = run_isolated(branches, true);
                (b, s)
            } else {
                let s = run_isolated(branches, true);
                let b = run_isolated(branches, false);
                (b, s)
            };
            assert_eq!(base.landed + base.lost_or_conflicted, branches);
            assert_eq!(spec.landed + spec.lost_or_conflicted, branches);
            base_wall.push(base.wall_ms);
            spec_wall.push(spec.wall_ms);
            base_cpu.push(base.cpu_delta_ms);
            spec_cpu.push(spec.cpu_delta_ms);
            base_odb.push(base.odb_bytes as f64 / 1024.0);
            spec_odb.push(spec.odb_bytes as f64 / 1024.0);
            peak_rss = peak_rss.max(base.peak_rss_mib).max(spec.peak_rss_mib);
            total_hits += spec.train_hits;
            total_invalidations += spec.train_invalidations;
            total_lost += base.lost_or_conflicted + spec.lost_or_conflicted;
        }

        let b_stats = summarize(base_wall);
        let s_stats = summarize(spec_wall);
        let b_cpu = summarize(base_cpu);
        let s_cpu = summarize(spec_cpu);
        let b_odb = summarize(base_odb);
        let s_odb = summarize(spec_odb);
        let speedup = b_stats.min_ms / s_stats.min_ms.max(0.001);
        let delta_ms = b_stats.min_ms - s_stats.min_ms;
        let beyond_iqr = if delta_ms > b_stats.iqr_ms {
            "yes"
        } else {
            "no"
        };

        println!(
            "| {branches} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | **{:.2}x** | {:+.1} ms ({beyond_iqr}) | {} | {} | {} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} |",
            b_stats.min_ms,
            b_stats.median_ms,
            b_stats.iqr_ms,
            s_stats.min_ms,
            s_stats.median_ms,
            speedup,
            delta_ms,
            total_hits / runs,
            total_invalidations / runs,
            total_lost,
            b_cpu.median_ms,
            s_cpu.median_ms,
            peak_rss,
            b_odb.median_ms,
            s_odb.median_ms,
        );
    }
}
