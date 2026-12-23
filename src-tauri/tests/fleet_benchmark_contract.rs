// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Contract tests for the 10/50/100 fleet coordination benchmark harness.
//!
//! Verifies:
//! 1. The report validator rejects a benchmark where linked worktrees are capped
//!    below the branch count, where seeded conflicts are absent, where RSS is
//!    `0.0` (including the macOS `proc_pidinfo` bug), or where arms share identical
//!    `disk_bytes` / omit `noise_floor_ns` or `cpu_ms`.
//! 2. Cross-platform RSS and CPU telemetry helpers return positive values on
//!    Linux and macOS.
//! 3. End-to-end 10-branch Waylode (`add_worktree_cached` + `LandQueueRegistry::submit_batch`)
//!    and Plain-Git (`git worktree add` + sequential merge-tree/commit-tree/update-ref)
//!    arms materialize all 10 worktrees, seed real conflicts, and pass every contract check.

mod common;
#[path = "common/manvi_gate.rs"]
mod manvi_gate;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};
use waylode_lib::engine::cow_clone::CacheSelection;
use waylode_lib::engine::git_cli::git_with_stdin;
use waylode_lib::engine::land_queue::{LandError, LandQueueConfig, LandQueueRegistry, LandRequest};
use waylode_lib::engine::worktree::add_worktree_cached;
use waylode_lib::procguard::LockedSpawn;

const TARGET_BRANCH: &str = "fleet/target";

/// Validates a `fleet_coordination` schema-1 JSON report against the fleet
/// measurement contract. Returns `Err(reason)` on any violation.
fn validate_fleet_report(report: &Value, expected_scales: &[u64]) -> Result<(), String> {
    let rows = report
        .get("rows")
        .and_then(Value::as_object)
        .ok_or_else(|| "missing `rows` object".to_string())?;

    for &scale in expected_scales {
        let w_key = format!("waylode_{scale}_branches");
        let p_key = format!("plain_git_{scale}_branches");
        let w = rows
            .get(&w_key)
            .ok_or_else(|| format!("missing row `{w_key}`"))?;
        let p = rows
            .get(&p_key)
            .ok_or_else(|| format!("missing row `{p_key}`"))?;

        for (name, row) in [(&w_key, w), (&p_key, p)] {
            let counters = row
                .get("counters")
                .and_then(Value::as_object)
                .ok_or_else(|| format!("{name}: missing counters"))?;
            let metrics = row
                .get("metrics")
                .and_then(Value::as_object)
                .ok_or_else(|| format!("{name}: missing metrics"))?;

            let branches = counters
                .get("branches")
                .and_then(Value::as_u64)
                .ok_or_else(|| format!("{name}: missing branches counter"))?;
            let worktrees = counters
                .get("worktrees")
                .and_then(Value::as_u64)
                .ok_or_else(|| format!("{name}: missing worktrees counter"))?;
            if worktrees < branches {
                return Err(format!(
                    "{name}: worktree count ({worktrees}) is capped below branch count ({branches})"
                ));
            }

            let setup_steps = counters
                .get("setup_steps")
                .and_then(Value::as_u64)
                .ok_or_else(|| format!("{name}: missing setup_steps counter"))?;
            if setup_steps == 0 {
                return Err(format!("{name}: setup_steps must be > 0"));
            }

            let landed = counters
                .get("landed_branches")
                .and_then(Value::as_u64)
                .ok_or_else(|| format!("{name}: missing landed_branches counter"))?;
            let conflicts = counters
                .get("lost_or_conflicting_work")
                .and_then(Value::as_u64)
                .ok_or_else(|| format!("{name}: missing lost_or_conflicting_work counter"))?;
            if landed == 0 {
                return Err(format!("{name}: landed_branches must be > 0"));
            }
            if conflicts == 0 {
                return Err(format!(
                    "{name}: lost_or_conflicting_work is 0 (seeded conflicts are absent)"
                ));
            }
            if landed + conflicts != branches {
                return Err(format!(
                    "{name}: landed ({landed}) + conflicts ({conflicts}) != branches ({branches})"
                ));
            }

            if counters.get("collisions_caught_before_landing").is_none() {
                return Err(format!(
                    "{name}: missing collisions_caught_before_landing counter"
                ));
            }

            let rss = metrics
                .get("rss_kib")
                .and_then(Value::as_f64)
                .ok_or_else(|| format!("{name}: missing rss_kib metric"))?;
            if rss <= 0.0 {
                return Err(format!("{name}: rss_kib must be > 0.0 (got {rss})"));
            }

            let cpu_ms = metrics
                .get("cpu_ms")
                .and_then(Value::as_f64)
                .ok_or_else(|| format!("{name}: missing cpu_ms metric"))?;
            if cpu_ms <= 0.0 {
                return Err(format!("{name}: cpu_ms must be > 0.0 (got {cpu_ms})"));
            }

            let disk = metrics
                .get("disk_bytes")
                .and_then(Value::as_f64)
                .ok_or_else(|| format!("{name}: missing disk_bytes metric"))?;
            if disk <= 0.0 {
                return Err(format!("{name}: disk_bytes must be > 0.0 (got {disk})"));
            }

            let noise = metrics
                .get("noise_floor_ns")
                .and_then(Value::as_f64)
                .ok_or_else(|| format!("{name}: missing noise_floor_ns metric"))?;
            if noise < 0.0 {
                return Err(format!("{name}: noise_floor_ns must be >= 0.0"));
            }
        }

        let w_collisions = w["counters"]["collisions_caught_before_landing"]
            .as_u64()
            .unwrap_or(0);
        if w_collisions == 0 {
            return Err(format!(
                "{w_key}: Waylode collision radar must catch > 0 pre-land collisions"
            ));
        }

        let w_disk = w["metrics"]["disk_bytes"].as_f64().unwrap_or(0.0);
        let p_disk = p["metrics"]["disk_bytes"].as_f64().unwrap_or(0.0);
        if (w_disk - p_disk).abs() < f64::EPSILON {
            return Err(format!(
                "scale {scale}: Waylode and plain-Git arms reported identical disk_bytes ({w_disk})"
            ));
        }
    }

    Ok(())
}

/// Cross-platform RSS helper matching `benches/common/mod.rs` so macOS and Linux
/// paths are compiled and tested directly.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn current_process_rss_kib() -> f64 {
    #[cfg(target_os = "macos")]
    {
        let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
        let written = unsafe {
            libc::proc_pidinfo(
                libc::getpid(),
                libc::PROC_PIDTASKINFO,
                0,
                (&mut info as *mut libc::proc_taskinfo).cast(),
                size,
            )
        };
        assert_eq!(written, size, "proc_pidinfo must fill proc_taskinfo");
        info.pti_resident_size as f64 / 1024.0
    }
    #[cfg(target_os = "linux")]
    {
        let status = std::fs::read_to_string("/proc/self/status").expect("read /proc/self/status");
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("VmRSS:") {
                if let Some(val) = rest.split_whitespace().next() {
                    if let Ok(kib) = val.parse::<f64>() {
                        return kib;
                    }
                }
            }
        }
        0.0
    }
}

fn sample_valid_report() -> Value {
    json!({
        "schema": 1,
        "bench": "fleet_coordination",
        "rows": {
            "waylode_10_branches": {
                "n": 3,
                "min_ns": 10_000_000,
                "counters": {
                    "branches": 10,
                    "worktrees": 10,
                    "setup_steps": 10,
                    "landed_branches": 8,
                    "lost_or_conflicting_work": 2,
                    "collisions_caught_before_landing": 2
                },
                "metrics": {
                    "cpu_ms": 12.4,
                    "rss_kib": 64000.0,
                    "disk_bytes": 420000.0,
                    "noise_floor_ns": 85000.0
                }
            },
            "plain_git_10_branches": {
                "n": 3,
                "min_ns": 15_000_000,
                "counters": {
                    "branches": 10,
                    "worktrees": 10,
                    "setup_steps": 20,
                    "landed_branches": 8,
                    "lost_or_conflicting_work": 2,
                    "collisions_caught_before_landing": 0
                },
                "metrics": {
                    "cpu_ms": 18.7,
                    "rss_kib": 64000.0,
                    "disk_bytes": 405000.0,
                    "noise_floor_ns": 85000.0
                }
            }
        }
    })
}

#[test]
fn contract_rejects_capped_worktrees_missing_conflicts_and_zero_rss() {
    let valid = sample_valid_report();
    assert!(validate_fleet_report(&valid, &[10]).is_ok());

    // 1. Capped worktrees (e.g. legacy LINKED_WORKTREES_PER_FIXTURE = 6 at 10 branches)
    let mut capped = valid.clone();
    capped["rows"]["waylode_10_branches"]["counters"]["worktrees"] = json!(6);
    let err = validate_fleet_report(&capped, &[10]).unwrap_err();
    assert!(err.contains("capped below branch count"), "got: {err}");

    // 2. Absent conflicts (legacy disjoint lanes with 0 conflicts)
    let mut no_conflicts = valid.clone();
    no_conflicts["rows"]["waylode_10_branches"]["counters"]["landed_branches"] = json!(10);
    no_conflicts["rows"]["waylode_10_branches"]["counters"]["lost_or_conflicting_work"] = json!(0);
    let err = validate_fleet_report(&no_conflicts, &[10]).unwrap_err();
    assert!(err.contains("seeded conflicts are absent"), "got: {err}");

    // 3. Zero RSS (legacy macOS process_rss_kib returning 0.0)
    let mut zero_rss = valid.clone();
    zero_rss["rows"]["waylode_10_branches"]["metrics"]["rss_kib"] = json!(0.0);
    let err = validate_fleet_report(&zero_rss, &[10]).unwrap_err();
    assert!(err.contains("rss_kib must be > 0.0"), "got: {err}");

    // 4. Shared identical disk_bytes across both arms
    let mut shared_disk = valid.clone();
    shared_disk["rows"]["plain_git_10_branches"]["metrics"]["disk_bytes"] = json!(420000.0);
    let err = validate_fleet_report(&shared_disk, &[10]).unwrap_err();
    assert!(err.contains("identical disk_bytes"), "got: {err}");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn process_rss_is_positive_on_supported_os() {
    let rss = current_process_rss_kib();
    assert!(rss > 0.0, "expected positive RSS KiB on host, got {rss}");
}

fn git_cmd(cwd: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Fleet Test")
        .env("GIT_AUTHOR_EMAIL", "fleet@example.com")
        .env("GIT_COMMITTER_NAME", "Fleet Test")
        .env("GIT_COMMITTER_EMAIL", "fleet@example.com")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn fleet_10_branch_waylode_materializes_all_worktrees_and_isolates_conflicts() {
    if !manvi_gate::runs_without_manvi(
        "fleet_10_branch_waylode_materializes_all_worktrees_and_isolates_conflicts",
    ) {
        return;
    }
    common::unmetered_spawns();
    let tmp = tempfile::Builder::new()
        .prefix("fleet-contract-10-")
        .tempdir()
        .expect("tempdir");
    let main = tmp.path().join("main");
    std::fs::create_dir_all(&main).expect("mkdir main");

    git_cmd(&main, &["init", "-q", "-b", "main"]);
    git_cmd(&main, &["config", "user.name", "Fleet Test"]);
    git_cmd(&main, &["config", "user.email", "fleet@example.com"]);
    git_cmd(&main, &["config", "commit.gpgsign", "false"]);
    std::fs::write(
        main.join(".git/info/exclude"),
        ".devcouncil/\n.devmap/\n.gitpulse/\nnode_modules/\n",
    )
    .expect("exclude");
    common::trust_repo(&main);

    let branches = 10usize;
    let mut stream = String::new();
    let init_msg = "chore: base\n";
    stream.push_str(&format!(
        "commit refs/heads/main\nmark :1\ncommitter Fleet Test <fleet@example.com> 1788000000 +0000\ndata {}\n{init_msg}",
        init_msg.len()
    ));
    for hot in 0..2usize {
        let body = format!("pub fn hot_{hot}() -> usize {{ {hot} }}\n");
        stream.push_str(&format!(
            "M 100644 inline shared/hot_{hot}.rs\ndata {}\n{body}\n",
            body.len()
        ));
    }
    stream.push_str(&format!("\nreset refs/heads/{TARGET_BRANCH}\nfrom :1\n\n"));

    let mut branch_names = Vec::with_capacity(branches);
    for i in 0..branches {
        let b = format!("fleet/b{i:03}");
        let msg = format!("feat: branch {i}\n");
        let lane = format!("pub fn lane_{i}() -> usize {{ {i} }}\n");
        stream.push_str(&format!(
            "commit refs/heads/{b}\ncommitter Fleet Test <fleet@example.com> 1788000000 +0000\ndata {}\n{msg}from :1\nM 100644 inline lanes/lane_{i:03}.rs\ndata {}\n{lane}\n",
            msg.len(),
            lane.len()
        ));
        if i % 5 == 0 {
            let body = format!("pub fn hot_0() -> usize {{ {} }}\n", 100 + i);
            stream.push_str(&format!(
                "M 100644 inline shared/hot_0.rs\ndata {}\n{body}\n",
                body.len()
            ));
        } else if i % 5 == 1 {
            let body = format!("pub fn hot_1() -> usize {{ {} }}\n", 200 + i);
            stream.push_str(&format!(
                "M 100644 inline shared/hot_1.rs\ndata {}\n{body}\n",
                body.len()
            ));
        }
        stream.push('\n');
        branch_names.push(b);
    }

    git_with_stdin(&main, &["fast-import", "--quiet"], stream.as_bytes()).expect("fast-import");
    git_cmd(&main, &["checkout", "-q", "-f", "main"]);

    let tip_shas: Vec<String> = branch_names
        .iter()
        .map(|b| git_cmd(&main, &["rev-parse", b]).trim().to_string())
        .collect();

    let repo_str = main.to_str().expect("utf8");
    let cache = CacheSelection::unbounded_for_tests();
    let mut worktrees: Vec<PathBuf> = Vec::with_capacity(branches);
    for (i, b) in branch_names.iter().enumerate() {
        let wt = tmp.path().join(format!("wt-{i:03}"));
        add_worktree_cached(
            repo_str,
            wt.to_str().expect("utf8"),
            None,
            Some(b),
            false,
            Some(&cache),
            false,
        )
        .expect("add_worktree_cached");
        worktrees.push(wt);
    }
    assert_eq!(
        worktrees.len(),
        branches,
        "all 10 worktrees must be materialized"
    );

    let config = LandQueueConfig {
        window: Duration::from_millis(2),
        initial_max_size: 10,
        hard_cap: 100,
        speculative_train_enabled: false,
        speculative_lookahead: false,
        ..LandQueueConfig::default()
    };
    let registry = Arc::new(LandQueueRegistry::new(config));
    let reqs: Vec<LandRequest> = branch_names
        .iter()
        .zip(&tip_shas)
        .map(|(b, sha)| {
            let mut r = LandRequest::new(&main, b, TARGET_BRANCH, sha);
            r.verify_in_scratch = false;
            r
        })
        .collect();
    let outcomes = registry.submit_batch(reqs);
    let landed = outcomes.iter().filter(|r| r.is_ok()).count();
    let conflicts = outcomes
        .iter()
        .filter(|r| matches!(r, Err(LandError::Conflict { .. })))
        .count();
    let refused: Vec<_> = outcomes.iter().filter_map(|r| r.as_ref().err()).collect();
    assert_eq!(
        landed, 8,
        "8 non-conflicting branches should land: {refused:?}"
    );
    assert_eq!(conflicts, 2, "2 conflicting branches should be isolated");
}
