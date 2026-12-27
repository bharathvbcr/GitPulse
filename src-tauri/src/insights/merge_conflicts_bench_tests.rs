// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Benchmark, not a correctness test: what one pair costs
//! `gitpulse_merge_conflicts`, on a repository of 2,000 tracked files. Run by
//! name, `cargo test --manifest-path src-tauri/Cargo.toml --lib -- --ignored
//! --exact insights::merge_conflicts_bench_tests::bench_merge_tree_per_pair`.
//!
//! Three rows, interleaved, min and median of the rounds, with the host load:
//! `merge_tree_candidate` on a clean pair and on a conflicting pair, and a raw
//! `git merge-tree --write-tree` as the control. The control writes its merged
//! tree into the fixture's object store, which the quarantine exists to
//! prevent, so it is a control and never a code path.

use super::*;
use crate::engine::object_quarantine::{merge_tree_candidate, MergeCandidate};
use crate::insights::merge_conflicts::merge_conflicts_from_lanes;
use crate::test_support::{git_in, trust_repo};
use std::time::Instant;

const FILES: usize = 2_000;
const DIRS: usize = 50;
const ROUNDS: usize = 15;

fn load() -> String {
    use crate::procguard::LockedSpawn;
    std::process::Command::new("sysctl")
        .args(["-n", "vm.loadavg"])
        .output_locked()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .unwrap_or_default()
}

fn head(dir: &std::path::Path) -> String {
    crate::engine::git_cli::git_text(dir, &["rev-parse", "HEAD"])
        .expect("rev-parse")
        .trim()
        .to_string()
}

/// A branch off `main` with one file rewritten; returns its commit.
fn lane(dir: &std::path::Path, name: &str, file: &str, content: &str) -> String {
    git_in(dir, &["checkout", "-q", "-b", name, "main"]);
    crate::test_support::write(dir, file, content);
    git_in(dir, &["add", "-A"]);
    git_in(dir, &["commit", "-q", "-m", name]);
    let oid = head(dir);
    git_in(dir, &["checkout", "-q", "main"]);
    oid
}

fn row(name: &str, mut times: Vec<f64>) {
    times.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
    println!(
        "BENCH merge_conflicts {name}: min_ms={:.2} median_ms={:.2} n={}",
        times[0],
        times[times.len() / 2],
        times.len()
    );
}

#[test]
#[ignore = "benchmark: run explicitly"]
fn bench_merge_tree_per_pair() {
    let dir = tempfile::tempdir().expect("repo");
    let repo = dir.path().canonicalize().expect("canonical");
    git_in(&repo, &["init", "-q", "-b", "main"]);
    trust_repo(&repo);
    for index in 0..FILES {
        let file = format!("d{:03}/f{index:06}.rs", index % DIRS);
        let text: String = (0..24)
            .map(|line| {
                format!(
                    "// file {index} line {line}: let v_{line} = {};\n",
                    index + line
                )
            })
            .collect();
        crate::test_support::write(&repo, &file, &text);
    }
    git_in(&repo, &["add", "-A"]);
    git_in(&repo, &["commit", "-q", "-m", "initial tree"]);
    let left = lane(&repo, "bench/left", "d000/f000000.rs", "left edit\n");
    let disjoint = lane(
        &repo,
        "bench/disjoint",
        "d001/f000001.rs",
        "disjoint edit\n",
    );
    let same = lane(&repo, "bench/same", "d000/f000000.rs", "same-lines edit\n");

    let budget = Duration::from_secs(60);
    let (mut clean, mut conflict, mut raw) = (Vec::new(), Vec::new(), Vec::new());
    for round in 0..ROUNDS + 2 {
        let started = Instant::now();
        let answer = merge_tree_candidate(&repo, &left, &disjoint, Instant::now() + budget);
        let took = started.elapsed().as_secs_f64() * 1000.0;
        assert!(matches!(answer, MergeCandidate::Clean { .. }), "{answer:?}");
        let started = Instant::now();
        let answer = merge_tree_candidate(&repo, &left, &same, Instant::now() + budget);
        let took_conflict = started.elapsed().as_secs_f64() * 1000.0;
        assert!(
            matches!(answer, MergeCandidate::Conflict { .. }),
            "{answer:?}"
        );
        let started = Instant::now();
        git_in(&repo, &["merge-tree", "--write-tree", &left, &disjoint]);
        let took_raw = started.elapsed().as_secs_f64() * 1000.0;
        // Two warm-up rounds are not recorded.
        if round >= 2 {
            clean.push(took);
            conflict.push(took_conflict);
            raw.push(took_raw);
        }
    }
    println!("BENCH merge_conflicts load={}", load());
    row("merge_tree_candidate clean pair", clean);
    row("merge_tree_candidate conflict pair", conflict);
    row("raw git merge-tree clean pair (control)", raw);
}

#[test]
#[ignore = "benchmark: run explicitly"]
fn bench_fleet_prefilter_10_50_100() {
    use crate::engine::git_cli::git_captured_with_stdin_timeout;
    use crate::engine::worktree::{StatusRead, WorktreeInfo};
    use crate::insights::merge_conflicts::{merge_conflicts_from_lanes, MAX_MERGE_PAIRS};

    let dir = tempfile::tempdir().expect("repo");
    let repo = dir.path().canonicalize().expect("canonical");
    git_in(&repo, &["init", "-q", "-b", "main"]);
    trust_repo(&repo);
    crate::test_support::write(&repo, "hot_a.rs", "base\n");
    crate::test_support::write(&repo, "hot_b.rs", "base\n");
    git_in(&repo, &["add", "-A"]);
    git_in(&repo, &["commit", "-q", "-m", "base"]);
    let base_oid = head(&repo);

    let make_commit = |file: &str, content: &str, msg: &str| -> String {
        let blob = git_captured_with_stdin_timeout(
            &repo,
            &["hash-object", "-w", "--stdin"],
            content.as_bytes(),
            Duration::from_secs(5),
        )
        .unwrap();
        let blob_oid = String::from_utf8_lossy(&blob.stdout).trim().to_string();
        let ls = crate::engine::git_cli::git_text(&repo, &["ls-tree", &base_oid]).unwrap();
        let mut tree_input = String::new();
        let mut replaced = false;
        for line in ls.lines() {
            if line.ends_with(&format!("\t{file}")) {
                tree_input.push_str(&format!("100644 blob {blob_oid}\t{file}\n"));
                replaced = true;
            } else {
                tree_input.push_str(line);
                tree_input.push('\n');
            }
        }
        if !replaced {
            tree_input.push_str(&format!("100644 blob {blob_oid}\t{file}\n"));
        }
        let tree = git_captured_with_stdin_timeout(
            &repo,
            &["mktree"],
            tree_input.as_bytes(),
            Duration::from_secs(5),
        )
        .unwrap();
        let tree_oid = String::from_utf8_lossy(&tree.stdout).trim().to_string();
        crate::engine::git_cli::git_text(
            &repo,
            &["commit-tree", &tree_oid, "-p", &base_oid, "-m", msg],
        )
        .unwrap()
        .trim()
        .to_string()
    };

    let make_wt = |name: String, oid: String, is_main: bool| WorktreeInfo {
        path: repo
            .join(format!(".lanes/{name}"))
            .to_string_lossy()
            .into_owned(),
        name: name.clone(),
        head: oid,
        branch: Some(name),
        is_bare: false,
        is_detached: false,
        is_main,
        is_locked: false,
        lock_reason: None,
        is_prunable: false,
        prunable_reason: None,
        dirty_files: Some(0),
        diff_stat: None,
        main_divergence: None,
        active_routes: Vec::new(),
        scan_note: None,
        status_read: StatusRead::NotRead,
    };

    let fleet_sizes = [10usize, 50usize, 100usize];
    let mut fleets: Vec<(usize, Vec<WorktreeInfo>)> = Vec::new();
    for &n in &fleet_sizes {
        let mut wts = vec![make_wt("main".into(), base_oid.clone(), true)];
        for i in 0..(n - 1) {
            let (file, content) = if i < 3 {
                ("hot_a.rs".to_string(), format!("hot_a edit {i}\n"))
            } else if i < 6 {
                ("hot_b.rs".to_string(), format!("hot_b edit {i}\n"))
            } else {
                (format!("disjoint_{i:03}.rs"), format!("disjoint {i}\n"))
            };
            let oid = make_commit(&file, &content, &format!("fleet-{n}-lane-{i}"));
            wts.push(make_wt(format!("lane-{i:03}"), oid, false));
        }
        fleets.push((n, wts));
    }

    let rounds = 7usize;
    let mut wall_ms: Vec<Vec<f64>> = vec![Vec::new(); fleet_sizes.len()];
    let mut cpu_ms: Vec<Vec<f64>> = vec![Vec::new(); fleet_sizes.len()];
    let mut last_summary: Vec<(u32, u32, u32, u32, bool)> =
        vec![(0, 0, 0, 0, false); fleet_sizes.len()];

    // Interleaved rounds across 10, 50, and 100 branches (1 warm-up + `rounds` measured).
    for round in 0..=rounds {
        for (idx, (_n, wts)) in fleets.iter().enumerate() {
            let refs: Vec<&WorktreeInfo> = wts.iter().collect();
            let cpu_before = crate::sysload::try_thread_cpu();
            let started = Instant::now();
            let report = merge_conflicts_from_lanes(
                &repo,
                &refs,
                None,
                MAX_MERGE_PAIRS,
                Duration::from_secs(25),
            );
            let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;
            let cpu_elapsed_ms = match (cpu_before, crate::sysload::try_thread_cpu()) {
                (Some(a), Some(b)) => b.saturating_sub(a).as_secs_f64() * 1000.0,
                _ => 0.0,
            };
            assert!(report.ok, "{report:?}");
            assert!(!report.truncated, "{report:?}");
            if round >= 1 {
                wall_ms[idx].push(elapsed_ms);
                cpu_ms[idx].push(cpu_elapsed_ms);
                last_summary[idx] = (
                    report.pairs_total,
                    report.pairs_checked,
                    report.disjoint_skipped,
                    report.conflict,
                    report.truncated,
                );
            }
        }
    }

    for (idx, &n) in fleet_sizes.iter().enumerate() {
        let mut w = wall_ms[idx].clone();
        w.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mut c = cpu_ms[idx].clone();
        c.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let min_w = w[0];
        let med_w = w[w.len() / 2];
        let noise_floor_ms = w[w.len() - 1] - min_w;
        let (total, checked, skipped, conflicts, truncated) = last_summary[idx];
        println!(
            "BENCH fleet_prefilter branches={n}: pairs_total={total} pairs_checked={checked} \
             disjoint_skipped={skipped} conflicts={conflicts} truncated={truncated} \
             wall_min_ms={min_w:.2} wall_median_ms={med_w:.2} noise_floor_ms={noise_floor_ms:.2} \
             cpu_min_ms={:.2} n={}",
            c[0],
            w.len()
        );
    }
}

fn dir_bytes(path: &std::path::Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(path) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                total += dir_bytes(&p);
            } else if let Ok(meta) = entry.metadata() {
                total += meta.len();
            }
        }
    }
    total
}

fn proc_rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            return rest.split_whitespace().next()?.parse::<u64>().ok();
        }
    }
    None
}

fn proc_cpu_ticks() -> Option<(u64, u64)> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let rparen = stat.rfind(')')?;
    let fields: Vec<&str> = stat[rparen + 2..].split_whitespace().collect();
    // utime is field 14 (index 11 after state), stime is field 15 (index 12)
    let utime = fields.get(11)?.parse::<u64>().ok()?;
    let stime = fields.get(12)?.parse::<u64>().ok()?;
    Some((utime, stime))
}

/// Emulates the pre-change baseline: 64-worktree cap, 64-pair cap, and
/// default-branch-first pair ordering (before overlap became the primary key).
fn run_baseline_64_default_first(
    repo: &std::path::Path,
    lanes: &[&crate::engine::worktree::WorktreeInfo],
) -> (u32, u32, u32, u32) {
    use crate::engine::object_quarantine::ObjectQuarantine;
    let valid: Vec<&crate::engine::worktree::WorktreeInfo> = lanes
        .iter()
        .copied()
        .take(64)
        .filter(|w| !w.is_bare && crate::engine::git_writer::is_full_oid(&w.head))
        .collect();
    let mut pairs = Vec::new();
    for (i, a) in valid.iter().enumerate() {
        for (off, b) in valid[i + 1..].iter().enumerate() {
            if a.head != b.head {
                pairs.push((i, i + 1 + off));
            }
        }
    }
    let pairs_total = pairs.len() as u32;
    // Old sort order: involves_default first, then active_count (0 here), then (i, j).
    pairs.sort_by_key(|&(i, j)| {
        let involves_default = valid[i].is_main || valid[j].is_main;
        (u8::from(!involves_default), i, j)
    });
    let selected: Vec<(usize, usize)> = pairs.into_iter().take(64).collect();
    let deadline = Instant::now() + Duration::from_secs(25);
    let mut conflicts = 0u32;
    if let Ok(mut stream) = ObjectQuarantine::open_stream(repo, deadline) {
        for (ai, bi) in &selected {
            let verdict =
                stream.merge_candidate_until(&valid[*ai].head, &valid[*bi].head, deadline);
            if matches!(verdict, MergeCandidate::Conflict { .. }) {
                conflicts += 1;
            }
        }
    }
    (
        valid.len() as u32,
        pairs_total,
        selected.len() as u32,
        conflicts,
    )
}

#[test]
#[ignore = "benchmark: run explicitly"]
fn bench_fleet_10_50_100_caps_and_priority_sampling() {
    use crate::engine::worktree::{StatusRead, WorktreeInfo};
    use std::path::PathBuf;

    let rounds = 5usize;
    let warmups = 1usize;

    for &branch_count in &[10usize, 50, 100] {
        let dir = tempfile::tempdir().expect("repo");
        let root = dir.path().canonicalize().expect("canonical");
        git_in(&root, &["init", "-q", "-b", "main"]);
        trust_repo(&root);
        crate::test_support::write(&root, "seed.txt", "base\n");
        for k in 0..10 {
            crate::test_support::write(&root, &format!("shared_{k}.txt"), "base line\n");
        }
        git_in(&root, &["add", "-A"]);
        git_in(&root, &["commit", "-q", "-m", "base"]);
        let base_oid = head(&root);

        let mut storage = vec![WorktreeInfo {
            path: root.to_string_lossy().into_owned(),
            name: "main".into(),
            head: base_oid.clone(),
            branch: Some("main".into()),
            is_bare: false,
            is_detached: false,
            is_main: true,
            is_locked: false,
            lock_reason: None,
            is_prunable: false,
            prunable_reason: None,
            dirty_files: Some(0),
            diff_stat: None,
            main_divergence: None,
            active_routes: Vec::new(),
            scan_note: None,
            status_read: StatusRead::NotRead,
        }];

        // Plant conflicting feature pairs spread across the fleet (including >64 for 100-branch).
        let conflict_groups: usize = match branch_count {
            10 => 2,
            50 => 6,
            _ => 10,
        };
        for i in 1..branch_count {
            let name = format!("lane-{i:03}");
            // Place conflict pairs near the end of the branch list so the old 64-branch cap
            // and default-first ordering miss them.
            let pair_idx = if i >= branch_count.saturating_sub(conflict_groups * 2) {
                Some((i - (branch_count - conflict_groups * 2)) / 2)
            } else {
                None
            };
            let (file, content) = match pair_idx {
                Some(g) => (format!("shared_{g}.txt"), format!("edit from {name}\n")),
                None => (format!("disjoint_{i:03}.txt"), format!("work {name}\n")),
            };
            let tip = lane(&root, &name, &file, &content);
            storage.push(WorktreeInfo {
                path: PathBuf::from(&root)
                    .join(format!(".lanes/{name}"))
                    .to_string_lossy()
                    .into_owned(),
                name: name.clone(),
                head: tip,
                branch: Some(name),
                is_bare: false,
                is_detached: false,
                is_main: false,
                is_locked: false,
                lock_reason: None,
                is_prunable: false,
                prunable_reason: None,
                dirty_files: Some(0),
                diff_stat: None,
                main_divergence: None,
                active_routes: Vec::new(),
                scan_note: None,
                status_read: StatusRead::NotRead,
            });
        }
        let refs: Vec<&WorktreeInfo> = storage.iter().collect();
        let disk_kib = dir_bytes(&root.join(".git")) / 1024;

        let mut base_ms = Vec::new();
        let mut post_ms = Vec::new();
        let mut base_stats = (0u32, 0u32, 0u32, 0u32);
        let mut post_stats = (0u32, 0u32, 0u32, 0u32);

        let cpu_before = proc_cpu_ticks();
        for round in 0..(rounds + warmups) {
            // Interleaved: baseline then post-change on even rounds, reversed on odd rounds.
            if round % 2 == 0 {
                let t0 = Instant::now();
                let bs = run_baseline_64_default_first(&root, &refs);
                let dt_b = t0.elapsed().as_secs_f64() * 1000.0;

                let t1 = Instant::now();
                let pr = merge_conflicts_from_lanes(
                    &root,
                    &refs,
                    None,
                    crate::insights::merge_conflicts::MAX_MERGE_PAIRS,
                    Duration::from_secs(25),
                );
                let dt_p = t1.elapsed().as_secs_f64() * 1000.0;

                if round >= warmups {
                    base_ms.push(dt_b);
                    post_ms.push(dt_p);
                    base_stats = bs;
                    post_stats = (pr.worktrees, pr.pairs_total, pr.pairs_checked, pr.conflict);
                }
            } else {
                let t1 = Instant::now();
                let pr = merge_conflicts_from_lanes(
                    &root,
                    &refs,
                    None,
                    crate::insights::merge_conflicts::MAX_MERGE_PAIRS,
                    Duration::from_secs(25),
                );
                let dt_p = t1.elapsed().as_secs_f64() * 1000.0;

                let t0 = Instant::now();
                let bs = run_baseline_64_default_first(&root, &refs);
                let dt_b = t0.elapsed().as_secs_f64() * 1000.0;

                if round >= warmups {
                    base_ms.push(dt_b);
                    post_ms.push(dt_p);
                    base_stats = bs;
                    post_stats = (pr.worktrees, pr.pairs_total, pr.pairs_checked, pr.conflict);
                }
            }
        }
        let cpu_after = proc_cpu_ticks();
        let cpu_delta = match (cpu_before, cpu_after) {
            (Some((u0, s0)), Some((u1, s1))) => {
                format!(
                    "user={}t sys={}t",
                    u1.saturating_sub(u0),
                    s1.saturating_sub(s0)
                )
            }
            _ => "n/a".to_string(),
        };
        base_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
        post_ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let base_noise = base_ms[base_ms.len() - 1] - base_ms[0];
        let post_noise = post_ms[post_ms.len() - 1] - post_ms[0];
        println!(
            "BENCH fleet={branch_count} planted_conflicts={conflict_groups} disk_kib={disk_kib} rss_kib={:?} cpu=({cpu_delta})",
            proc_rss_kib()
        );
        println!(
            "  BASELINE (64wt/64pairs/default-first): wt={} pairs={}/{} conflicts_caught={} min_ms={:.2} median_ms={:.2} max_ms={:.2} noise_floor_ms={:.2}",
            base_stats.0, base_stats.2, base_stats.1, base_stats.3,
            base_ms[0], base_ms[base_ms.len() / 2], base_ms[base_ms.len() - 1], base_noise
        );
        println!(
            "  POST     (128wt/1024pairs/prefilter+overlap): wt={} pairs={}/{} conflicts_caught={} min_ms={:.2} median_ms={:.2} max_ms={:.2} noise_floor_ms={:.2}",
            post_stats.0, post_stats.2, post_stats.1, post_stats.3,
            post_ms[0], post_ms[post_ms.len() / 2], post_ms[post_ms.len() - 1], post_noise
        );
        assert_eq!(
            post_stats.3, conflict_groups as u32,
            "post-change must catch all {conflict_groups} planted conflicts at {branch_count} branches"
        );
    }
}

/// CPU used by this process and by every child it has waited for, in seconds.
#[cfg(unix)]
fn cpu_seconds() -> f64 {
    [libc::RUSAGE_SELF, libc::RUSAGE_CHILDREN]
        .into_iter()
        .map(|who| {
            let mut usage = std::mem::MaybeUninit::<libc::rusage>::zeroed();
            // SAFETY: `rusage` is plain data that getrusage only writes.
            let usage = unsafe {
                assert_eq!(libc::getrusage(who, usage.as_mut_ptr()), 0);
                usage.assume_init()
            };
            [usage.ru_utime, usage.ru_stime]
                .iter()
                .map(|time| time.tv_sec as f64 + time.tv_usec as f64 / 1e6)
                .sum::<f64>()
        })
        .sum()
}

/// Every pair of forty lanes, answered by `merge_matrix` as a first call and by
/// git merging each pair whole, four streams at a time (`merge_whole_pairs`,
/// which is what a pair the matrix cannot answer still costs). Both must agree.
/// The lanes fork from four points of `main`, so no filter on a shared base
/// applies, and each edits files the others edit, moves one and adds one.
///
/// `cargo test --manifest-path src-tauri/Cargo.toml --lib -- --ignored --exact
/// insights::merge_conflicts_bench_tests::bench_matrix_against_a_merge_per_pair
/// --nocapture`
#[cfg(unix)]
#[test]
#[ignore = "benchmark: run explicitly"]
fn bench_matrix_against_a_merge_per_pair() {
    use crate::insights::{merge_conflicts::merge_whole_pairs, merge_matrix};
    const LANES: usize = 40;
    const REPEATS: usize = 5;

    let dir = tempfile::tempdir().expect("repo");
    let root = dir.path().canonicalize().expect("canonical");
    git_in(&root, &["init", "-q", "-b", "main"]);
    trust_repo(&root);
    let path = |n: usize| format!("d{:02}/s{:02}/f{n:04}.rs", n % 40, n % 7);
    let text = |n: usize, edits: &[(usize, String)]| -> String {
        (0..200)
            .map(|line| match edits.iter().find(|(at, _)| *at == line) {
                Some((_, edit)) => format!("{edit}\n"),
                None => format!("file {n} line {line}\n"),
            })
            .collect()
    };
    for n in 0..4_000 {
        crate::test_support::write(&root, &path(n), &text(n, &[]));
    }
    git_in(&root, &["add", "-A"]);
    git_in(&root, &["commit", "-q", "-m", "base"]);
    let mut lanes = Vec::new();
    for at in 0..LANES {
        if at % (LANES / 4) == 0 {
            crate::test_support::write(&root, &format!("main-{at}.txt"), "main moved on\n");
            git_in(&root, &["add", "-A"]);
            git_in(&root, &["commit", "-q", "-m", "main moves on"]);
        }
        git_in(
            &root,
            &["checkout", "-q", "-b", &format!("lane-{at}"), "main"],
        );
        for edit in 0..12 {
            // Files are shared by several lanes; some lines are too.
            let file = (at * 7 + edit * 13) % 60;
            let line = (at % 5) * 40 + edit;
            let change = [(line, format!("lane {at} was here"))];
            crate::test_support::write(&root, &path(file), &text(file, &change));
        }
        let moved = 100 + at;
        let to = format!("moved/{}/f{moved}.rs", at % 6);
        std::fs::create_dir_all(root.join(&to).parent().expect("parent")).expect("mkdir");
        std::fs::rename(root.join(path(moved)), root.join(&to)).expect("move");
        crate::test_support::write(&root, &format!("new/{at}.rs"), "new\n");
        git_in(&root, &["add", "-A"]);
        git_in(&root, &["commit", "-q", "-m", &format!("lane {at}")]);
        lanes.push(head(&root));
        git_in(&root, &["checkout", "-q", "main"]);
    }
    let pairs: Vec<(&str, &str)> = lanes
        .iter()
        .enumerate()
        .flat_map(|(i, a)| lanes[i + 1..].iter().map(move |b| (&a[..], &b[..])))
        .collect();
    let all: Vec<usize> = (0..pairs.len()).collect();

    println!("load before: {}", load());
    let mut times: [Vec<f64>; 4] = Default::default();
    for round in 0..=REPEATS {
        let deadline = Instant::now() + Duration::from_secs(600);
        let mut whole = Vec::new();
        let mut matrix = Vec::new();
        for turn in 0..2 {
            let (cpu, started) = (cpu_seconds(), Instant::now());
            let of = usize::from((turn + round) % 2 == 0);
            if of == 0 {
                whole = merge_whole_pairs(&root, &pairs, &all, deadline);
            } else {
                merge_matrix::forget();
                matrix = merge_matrix::answer(&root, &pairs, deadline).expect("answers");
            }
            // The first round only warms the page cache.
            if round > 0 {
                times[of].push(started.elapsed().as_secs_f64() * 1000.0);
                times[2 + of].push((cpu_seconds() - cpu) * 1000.0);
            }
        }
        for ((pair, whole), matrix) in pairs.iter().zip(&whole).zip(&matrix) {
            let matrix = matrix.as_ref().expect("nothing here needs a whole merge");
            match (whole, matrix) {
                (MergeCandidate::Clean { .. }, MergeCandidate::Clean { .. }) => {}
                _ => assert_eq!(whole, matrix, "{pair:?}"),
            }
        }
        let conflicts = whole
            .iter()
            .filter(|v| matches!(v, MergeCandidate::Conflict { .. }))
            .count();
        assert!(
            conflicts > 100 && conflicts < pairs.len() - 100,
            "{conflicts}"
        );
        if round == 0 {
            println!("{} pairs, {conflicts} of them conflict", pairs.len());
        }
    }
    let [whole_wall, matrix_wall, whole_cpu, matrix_cpu] = times;
    row("whole merges, wall", whole_wall);
    row("matrix first call, wall", matrix_wall);
    row("whole merges, cpu", whole_cpu);
    row("matrix first call, cpu", matrix_cpu);
    println!("load after: {}", load());
}

/// The read itself on a repository of your own, four calls in a row under its
/// real time limit: the first knows nothing. Then some pairs that are
/// listed as conflicts, and some of the same commits that are not listed and so
/// are clean, are checked against git merging each whole.
///
/// `MERGE_CONFLICTS_REPO=/path cargo test --manifest-path src-tauri/Cargo.toml
/// --lib -- --ignored --exact
/// insights::merge_conflicts_bench_tests::calls_on_a_repository_of_your_own
/// --nocapture`
#[test]
#[ignore = "benchmark: run explicitly, on a repository named in MERGE_CONFLICTS_REPO"]
fn calls_on_a_repository_of_your_own() {
    use crate::insights::merge_conflicts::{merge_conflicts, merge_whole_pairs};
    let Ok(repo) = std::env::var("MERGE_CONFLICTS_REPO") else {
        panic!("name a repository in MERGE_CONFLICTS_REPO");
    };
    trust_repo(std::path::Path::new(&repo));
    let mut last = None;
    for call in 1..=4 {
        let started = Instant::now();
        // As the MCP server asks: in the class that gets a quarter of the slots.
        let read = crate::engine::process::with_admission(
            crate::engine::process::Admission::Background,
            || merge_conflicts(&repo),
        );
        println!(
            "call {call}: {:.1} s, {} lanes, {} pairs, {} skipped, {} checked: {} clean, {} \
             conflict, {} unknown, {} of them not tried; load {}",
            started.elapsed().as_secs_f64(),
            read.worktrees,
            read.pairs_total,
            read.disjoint_skipped,
            read.pairs_checked,
            read.clean,
            read.conflict,
            read.unknown,
            read.not_tried,
            load(),
        );
        last = Some(read);
    }
    let read = last.expect("four calls");
    let listed: std::collections::HashMap<(&str, &str), &MergeCandidate> = read
        .items
        .iter()
        .map(|item| ((&item.a_head[..], &item.b_head[..]), &item.verdict))
        .collect();
    let mut heads: Vec<&str> = listed.keys().map(|(a, _)| *a).collect();
    heads.sort_unstable();
    heads.dedup();
    let is_listed = |a, b| listed.contains_key(&(a, b)) || listed.contains_key(&(b, a));
    let conflicts = listed
        .iter()
        .filter(|(_, verdict)| matches!(verdict, MergeCandidate::Conflict { .. }))
        .map(|(pair, _)| *pair)
        .take(40);
    let clean = heads
        .iter()
        .enumerate()
        .flat_map(|(at, a)| heads[at + 1..].iter().map(move |b| (*a, *b)))
        .filter(|(a, b)| !is_listed(a, b))
        .take(40);
    let pairs: Vec<(&str, &str)> = conflicts.chain(clean).collect();
    let all: Vec<usize> = (0..pairs.len()).collect();
    let deadline = Instant::now() + Duration::from_secs(900);
    let whole = merge_whole_pairs(std::path::Path::new(&repo), &pairs, &all, deadline);
    for (pair, git) in pairs.iter().zip(&whole) {
        match (listed.get(pair), git) {
            (None, MergeCandidate::Clean { .. }) => {}
            (mine, git) => assert_eq!(mine.copied(), Some(git), "{pair:?}"),
        }
    }
    println!("{} verdicts are the ones git gives", pairs.len());
}
