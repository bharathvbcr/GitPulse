// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Multi-agent fleet coordination benchmark across 10, 50, and 100 concurrent branches.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench fleet_coordination -- --smoke --json /tmp/fleet.json`
//!
//! Measures Waylode's end-to-end fleet coordination workflow against a local-first
//! plain-Git baseline inside the shared interleaved min-of-N harness (`benches/common`):
//! 1. Hermetic fixture setup at 10, 50, and 100 concurrent branches with same-second commits.
//! 2. Deterministic session attribution (`refs/notes/gitpulse/sessions` via `write_session_note`
//!    and `provenance::freshness_batch`, asserting 100% `recorded_note` resolution).
//! 3. Collision radar (`insights::collision_risk`, `insights::entity_collision::classify_parties`,
//!    and `engine::agent_bus::scan_parallel_agent_radar`).
//! 4. `agent_bus` lane claim updates (`register_or_update_lane` / `release_lane` respecting
//!    `MAX_ACTIVE_LANES`).
//! 5. Time to merged result (`git merge-tree --write-tree` across all N branches).
//!
//! An optional local competitor script can be benchmarked alongside the two default arms by
//! setting `GITPULSE_BENCH_COMPETITOR_CMD` (executed with `<repo_path> <branch_count>` via
//! `procguard::LockedSpawn` and recorded via `Report::extend_unrecorded` so default runs
//! remain completely hermetic and baseline rows never drift).

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use common::fixture::{count_git_processes, git, trust_repo};
use common::{interleave, Case, Report, Sample};
use waylode_lib::engine::agent_bus::{
    register_or_update_lane, release_lane, scan_parallel_agent_radar, MAX_ACTIVE_LANES,
};
use waylode_lib::engine::git_cli::{git_text, git_with_stdin};
use waylode_lib::engine::git_writer::{CommitSessionContext, GitWriter};
use waylode_lib::engine::provenance::{freshness_batch, SESSION_NOTES_REF};
use waylode_lib::insights::{collision_for_path, collision_risk};
use waylode_lib::procguard::LockedSpawn;

const FLEET_SIZES: [usize; 3] = [10, 50, 100];
const BASE_TIMESTAMP: i64 = 1_788_000_000;
const LINKED_WORKTREES_PER_FIXTURE: usize = 6;

struct FleetFixture {
    _tmp: tempfile::TempDir,
    main: PathBuf,
    worktrees: Vec<PathBuf>,
    branch_names: Vec<String>,
    tip_shas: Vec<String>,
    setup_ms: f64,
    disk_bytes: u64,
}

impl FleetFixture {
    fn repo_str(&self) -> &str {
        self.main.to_str().expect("fixture path is UTF-8")
    }
}

fn dir_size_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(entries) = std::fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if let Ok(meta) = entry.metadata() {
            if meta.is_dir() {
                total = total.saturating_add(dir_size_bytes(&p));
            } else {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

/// Best-effort current process RSS in KiB (Linux `/proc/self/status`, 0.0 elsewhere).
fn process_rss_kib() -> f64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
            for line in status.lines() {
                if let Some(rest) = line.strip_prefix("VmRSS:") {
                    if let Some(val) = rest.split_whitespace().next() {
                        if let Ok(kib) = val.parse::<f64>() {
                            return kib;
                        }
                    }
                }
            }
        }
        0.0
    }
    #[cfg(not(target_os = "linux"))]
    {
        0.0
    }
}

/// Builds a hermetic synthetic repository with `branches` concurrent branches
/// committing at the exact same second, deterministic session notes on every
/// branch tip, and linked worktrees carrying overlapping dirty edits.
fn build_fleet_fixture(branches: usize) -> FleetFixture {
    let started = Instant::now();
    let tmp = tempfile::Builder::new()
        .prefix(&format!("fleet-{branches}-"))
        .tempdir()
        .expect("create fleet temp dir");
    let main = tmp.path().join("main");
    std::fs::create_dir_all(&main).expect("create main dir");

    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["config", "user.name", "Fleet Bench"]);
    git(&main, &["config", "user.email", "fleet@example.com"]);
    git(&main, &["config", "commit.gpgsign", "false"]);
    git(&main, &["config", "gc.auto", "0"]);
    std::fs::write(
        main.join(".git/info/exclude"),
        ".devcouncil/\n.devmap/\n.gitpulse/\n",
    )
    .expect("write info/exclude");
    trust_repo(&main);

    // Build initial main commit + N same-second concurrent branches in one fast-import.
    let mut stream = String::with_capacity(branches * 512 + 4096);
    let init_msg = "chore: fleet base\n";
    stream.push_str(&format!(
        "commit refs/heads/main\nmark :1\ncommitter Fleet Bench <fleet@example.com> {BASE_TIMESTAMP} +0000\ndata {}\n{init_msg}",
        init_msg.len()
    ));
    for hot in 0..2usize {
        let body = format!(
            "pub fn hot_symbol_{hot}() -> usize {{\n    let base = {hot};\n    base + 1\n}}\n"
        );
        stream.push_str(&format!(
            "M 100644 inline shared/hot_{hot}.rs\ndata {}\n{body}\n",
            body.len()
        ));
    }
    for f in 0..16usize {
        let body = format!("pub const MODULE_{f}: usize = {f};\n");
        stream.push_str(&format!(
            "M 100644 inline src/mod_{f:02}.rs\ndata {}\n{body}\n",
            body.len()
        ));
    }
    stream.push('\n');

    git_with_stdin(&main, &["fast-import", "--quiet"], stream.as_bytes())
        .expect("fast-import fleet base");
    git(&main, &["checkout", "-q", "-f", "main"]);
    let base_sha = git(&main, &["rev-parse", "main"]).trim().to_string();

    // Create all N concurrent branch commits through production GitWriter session
    // wiring so deterministic refs/notes/gitpulse/sessions notes are recorded by
    // the real commit path rather than manual fixture seeding.
    let mut branch_names = Vec::with_capacity(branches);
    let mut tip_shas = Vec::with_capacity(branches);
    let repo_str = main.to_str().expect("utf-8 repo path");
    for i in 0..branches {
        let branch = format!("fleet/b{i:03}");
        git(&main, &["checkout", "-q", "-B", &branch, &base_sha]);
        std::fs::create_dir_all(main.join("lanes")).expect("create lanes dir");
        let rel_path = format!("lanes/lane_{i:03}.rs");
        let file_body = format!("pub fn lane_{i:03}_work() -> usize {{\n    {i} * 17 + 3\n}}\n");
        std::fs::write(main.join(&rel_path), file_body).expect("write lane file");
        let msg = format!("feat(lane-{i:03}): concurrent agent work");
        let session = CommitSessionContext {
            session_id: format!("fleet-session-{branches}-{i:03}"),
            actor_kind: "agent".to_string(),
            transcript_path: None,
            summary: Some(format!("agent commit on {branch}")),
        };
        GitWriter::commit_files_with_session(repo_str, &msg, &[rel_path], Some(&session))
            .expect("commit branch via production GitWriter session wiring");
        let sha = git(&main, &["rev-parse", "HEAD"]).trim().to_string();
        branch_names.push(branch);
        tip_shas.push(sha);
    }
    git(&main, &["checkout", "-q", "-f", "main"]);

    // Create linked worktrees with overlapping dirty edits on shared/hot_{0,1}.rs
    // so collision radar detects deterministic collisions across worktrees.
    let wt_count = LINKED_WORKTREES_PER_FIXTURE.min(branches);
    let mut worktrees = Vec::with_capacity(wt_count);
    for (w, branch) in branch_names.iter().take(wt_count).enumerate() {
        let wt_dir = tmp.path().join(format!("wt-{w:02}"));
        git(
            &main,
            &[
                "worktree",
                "add",
                "-q",
                wt_dir.to_str().expect("utf-8 wt dir"),
                branch,
            ],
        );
        let hot = w % 2;
        std::fs::write(
            wt_dir.join(format!("shared/hot_{hot}.rs")),
            format!(
                "pub fn hot_symbol_{hot}() -> usize {{\n    let base = {};\n    base + 1\n}}\n",
                100 + w
            ),
        )
        .expect("write overlapping edit");
        trust_repo(&wt_dir);
        worktrees.push(wt_dir);
    }

    let setup_ms = started.elapsed().as_secs_f64() * 1_000.0;
    let disk_bytes = dir_size_bytes(tmp.path());

    FleetFixture {
        _tmp: tmp,
        main,
        worktrees,
        branch_names,
        tip_shas,
        setup_ms,
        disk_bytes,
    }
}

/// Merges every branch tip in `tip_shas` against `main` in one batched
/// `git merge-tree --stdin --write-tree --no-messages -z` subprocess and
/// returns the count of clean merged trees.
fn merge_all_branches_batch(main: &Path, tip_shas: &[String]) -> u64 {
    let mut stdin = String::with_capacity(tip_shas.len() * 48);
    for sha in tip_shas {
        stdin.push_str("main ");
        stdin.push_str(sha);
        stdin.push('\n');
    }
    let raw = git_with_stdin(
        main,
        &[
            "merge-tree",
            "--stdin",
            "--write-tree",
            "--no-messages",
            "-z",
        ],
        stdin.as_bytes(),
    )
    .expect("batched merge-tree");
    let mut merged = 0u64;
    let mut fields = raw.split(|&b| b == 0);
    while let Some(status) = fields.next() {
        if status.is_empty() {
            continue;
        }
        assert_eq!(
            status,
            b"1",
            "expected clean merge status 1, got {:?}",
            String::from_utf8_lossy(status)
        );
        let tree = fields.next().expect("tree oid after clean status");
        assert!(!tree.is_empty(), "merged tree oid must be non-empty");
        merged += 1;
    }
    merged
}

struct WaylodeCounters {
    attributed_commits: u64,
    collisions_detected: u64,
    lanes_updated: u64,
    merged_branches: u64,
}

fn run_waylode_arm(fixture: &FleetFixture) -> WaylodeCounters {
    let repo = fixture.repo_str();
    let n = fixture.branch_names.len();

    // 1. Deterministic session attribution over all N branch tips.
    let rows = freshness_batch(repo, &fixture.tip_shas, Some("main"));
    assert_eq!(
        rows.len(),
        n,
        "every branch tip must return a provenance row"
    );
    let mut attributed_commits = 0u64;
    for row in &rows {
        assert_eq!(
            row.session_basis, "recorded_note",
            "managed commit must resolve via recorded_note"
        );
        let session = row.session.as_ref().expect("recorded session note");
        assert_eq!(session.attribution.as_deref(), Some("recorded"));
        attributed_commits += 1;
    }

    // 2. agent_bus lane updates across all N branches (bounded to MAX_ACTIVE_LANES live at once).
    let mut lanes_updated = 0u64;
    for (i, branch) in fixture.branch_names.iter().enumerate() {
        if i >= MAX_ACTIVE_LANES {
            let old_agent = format!("fleet-agent-{:03}", i - MAX_ACTIVE_LANES);
            let _ = release_lane(repo, &old_agent);
        }
        let agent_id = format!("fleet-agent-{i:03}");
        let claimed = if i < LINKED_WORKTREES_PER_FIXTURE {
            vec![format!("shared/hot_{}.rs", i % 2)]
        } else {
            vec![format!("lanes/lane_{i:03}.rs")]
        };
        let wt = fixture.worktrees.get(i).and_then(|p| p.to_str());
        register_or_update_lane(repo, &agent_id, branch, wt, &[], &claimed, &[])
            .expect("register_or_update_lane");
        lanes_updated += 1;
    }

    // 3. Collision radar: porcelain path scan + entity_collision enrichment + agent_bus radar.
    let risk = collision_risk(repo);
    let radar = scan_parallel_agent_radar(repo).expect("scan_parallel_agent_radar");
    let mut entity_collisions = 0u64;
    for item in &risk.items {
        let enriched = collision_for_path(repo, &item.path, None);
        if !enriched.items.is_empty() {
            entity_collisions += 1;
        }
    }
    let collisions_detected = (risk.items.len() as u64)
        .max(entity_collisions)
        .max(radar.claim_conflicts.len() as u64);
    assert!(
        collisions_detected > 0,
        "fixture seeds overlapping hot files so collision radar must report > 0"
    );

    // 4. Time to merged result: 3-way merge-tree for every branch against main.
    let merged_branches = merge_all_branches_batch(&fixture.main, &fixture.tip_shas);
    assert_eq!(merged_branches, n as u64);

    // Release active lanes so subsequent samples start from a clean bus state.
    let start_cleanup = n.saturating_sub(MAX_ACTIVE_LANES);
    for i in start_cleanup..n {
        let _ = release_lane(repo, &format!("fleet-agent-{i:03}"));
    }

    WaylodeCounters {
        attributed_commits,
        collisions_detected,
        lanes_updated,
        merged_branches,
    }
}

struct PlainGitCounters {
    attributed_commits: u64,
    collisions_detected: u64,
    merged_branches: u64,
}

fn run_plain_git_arm(fixture: &FleetFixture) -> PlainGitCounters {
    // 1. Enumerate worktrees.
    let wt_list =
        git_text(&fixture.main, &["worktree", "list", "--porcelain"]).expect("git worktree list");
    assert!(wt_list.contains("worktree "));

    // 2. Read session notes via plain git notes list.
    let ref_arg = format!("--ref={SESSION_NOTES_REF}");
    let notes_list = git_text(&fixture.main, &["notes", &ref_arg, "list"]).expect("git notes list");
    let noted: BTreeSet<&str> = notes_list
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .collect();
    let attributed_commits = fixture
        .tip_shas
        .iter()
        .filter(|sha| noted.contains(sha.as_str()))
        .count() as u64;
    assert_eq!(attributed_commits, fixture.tip_shas.len() as u64);

    // 3. Detect overlapping modified paths across linked worktrees via git status --porcelain.
    let mut path_counts: BTreeMap<String, usize> = BTreeMap::new();
    for wt in &fixture.worktrees {
        let status = git_text(wt, &["status", "--porcelain"]).expect("git status");
        for line in status.lines() {
            if let Some(path) = line.get(3..) {
                *path_counts.entry(path.trim().to_string()).or_default() += 1;
            }
        }
    }
    let collisions_detected = path_counts.values().filter(|&&c| c > 1).count() as u64;
    assert!(collisions_detected > 0);

    // 4. Time to merged result via batched plain git merge-tree --stdin.
    let merged_branches = merge_all_branches_batch(&fixture.main, &fixture.tip_shas);
    assert_eq!(merged_branches, fixture.tip_shas.len() as u64);

    PlainGitCounters {
        attributed_commits,
        collisions_detected,
        merged_branches,
    }
}

fn main() {
    let mut report = Report::new("fleet_coordination");
    let rounds = report.opts.samples(5);
    let warmup = report.opts.warmup(1);
    let competitor_cmd = std::env::var("GITPULSE_BENCH_COMPETITOR_CMD")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let fixtures: Vec<(usize, FleetFixture)> = FLEET_SIZES
        .iter()
        .map(|&n| {
            let fx = build_fleet_fixture(n);
            report.note(format!(
                "fixture_{n}_branches: setup={:.1}ms disk_bytes={} linked_worktrees={}",
                fx.setup_ms,
                fx.disk_bytes,
                fx.worktrees.len()
            ));
            (n, fx)
        })
        .collect();

    // Measure deterministic git process counts in one untimed pass before interleaved timing.
    let mut waylode_git_procs: Vec<u64> = Vec::with_capacity(fixtures.len());
    let mut plain_git_procs: Vec<u64> = Vec::with_capacity(fixtures.len());
    for (_, fx) in &fixtures {
        let (_, w_procs) = count_git_processes(|| run_waylode_arm(fx));
        let (_, p_procs) = count_git_processes(|| run_plain_git_arm(fx));
        waylode_git_procs.push(w_procs);
        plain_git_procs.push(p_procs);
    }

    // Build interleaved cases across all 10, 50, and 100-branch Waylode and plain-Git arms.
    let mut cases: Vec<Case<'_>> = Vec::with_capacity(fixtures.len() * 2);
    for (idx, (n, fx)) in fixtures.iter().enumerate() {
        let w_procs = waylode_git_procs[idx];
        let p_procs = plain_git_procs[idx];
        let branches_u64 = *n as u64;
        let disk = fx.disk_bytes as f64;

        cases.push(Case::new(format!("waylode_{n}_branches"), move || {
            let c = run_waylode_arm(fx);
            Sample::default()
                .counter("branches", branches_u64)
                .counter("attributed_commits", c.attributed_commits)
                .counter("collisions_detected", c.collisions_detected)
                .counter("lanes_updated", c.lanes_updated)
                .counter("merged_branches", c.merged_branches)
                .counter("git_processes", w_procs)
                .metric("disk_bytes", disk)
                .metric("rss_kib", process_rss_kib())
        }));

        cases.push(Case::new(format!("plain_git_{n}_branches"), move || {
            let c = run_plain_git_arm(fx);
            Sample::default()
                .counter("branches", branches_u64)
                .counter("attributed_commits", c.attributed_commits)
                .counter("collisions_detected", c.collisions_detected)
                .counter("merged_branches", c.merged_branches)
                .counter("git_processes", p_procs)
                .metric("disk_bytes", disk)
                .metric("rss_kib", process_rss_kib())
        }));
    }

    let rows = interleave(cases, rounds, warmup);
    for row in &rows {
        let min_ns = row.min().as_nanos().max(1) as f64;
        let p95_ns = row.p95().as_nanos() as f64;
        let spread_ns = p95_ns - min_ns;
        let ratio = p95_ns / min_ns;
        report.note(format!(
            "noise_floor {}: p95/min={ratio:.3}x spread_ms={:.3}",
            row.name,
            spread_ns / 1_000_000.0
        ));
    }
    report.extend(rows);

    // Optional gated local competitor arm (never active in default runs).
    if let Some(cmd) = competitor_cmd {
        let mut comp_cases: Vec<Case<'_>> = Vec::with_capacity(fixtures.len());
        for (n, fx) in &fixtures {
            let cmd_clone = cmd.clone();
            let repo = fx.repo_str().to_string();
            let branches_arg = n.to_string();
            let branches_u64 = *n as u64;
            comp_cases.push(
                Case::new(format!("competitor_{n}_branches"), move || {
                    let out = std::process::Command::new(&cmd_clone)
                        .arg(&repo)
                        .arg(&branches_arg)
                        .output_locked()
                        .expect("spawn GITPULSE_BENCH_COMPETITOR_CMD");
                    assert!(
                        out.status.success(),
                        "competitor command failed: {}",
                        String::from_utf8_lossy(&out.stderr)
                    );
                    Sample::default()
                        .counter("branches", branches_u64)
                        .metric("rss_kib", process_rss_kib())
                })
                .ungated(),
            );
        }
        let comp_rows = interleave(comp_cases, rounds, warmup);
        report.extend_unrecorded(comp_rows);
    }

    report.finish();
}
