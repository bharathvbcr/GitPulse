// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Multi-agent fleet coordination benchmark across 10, 50, and 100 concurrent branches.
//!
//! Run with:
//! `cargo bench --manifest-path src-tauri/Cargo.toml --bench fleet_coordination -- --smoke --json /tmp/fleet.json`
//!
//! Measures Waylode's end-to-end fleet coordination workflow against a local-first
//! plain-Git baseline inside the shared interleaved min-of-N harness (`benches/common`):
//! 1. Hermetic fixture setup at 10, 50, and 100 materialized worktrees (no 6-worktree cap):
//!    - Waylode arm: `engine::worktree::add_worktree_cached` with `CacheSelection`.
//!    - Plain-Git arm: `git worktree add` plus manual ignored-cache copy in a separate TempDir.
//! 2. Deterministic conflict seeding: a fixed share of branches touch disjoint lane files
//!    and a fixed share edit overlapping `shared/hot_{0,1}.rs` lines (both committed and
//!    dirty in their worktrees) so both arms face real merge contention.
//! 3. Production session attribution (`GitWriter::commit_files_with_session` +
//!    `provenance::freshness_batch`) without synthetic `write_session_note` pre-seeding.
//! 4. Pre-land collision radar (`insights::collision_risk`, `insights::collision_for_path`,
//!    `engine::agent_bus::scan_parallel_agent_radar`) and `agent_bus` lane updates.
//! 5. Real cumulative landing onto `refs/heads/fleet/target` (reset outside the timed span
//!    via `Sample::elapsed`):
//!    - Waylode arm: `LandQueueRegistry::submit_batch` (atomic CAS + conflict isolation).
//!    - Plain-Git arm: sequential `git merge-tree --write-tree` + `git commit-tree` +
//!      `git update-ref`.
//! 6. Cross-platform process + child CPU time (`cpu_ms`), RSS (`rss_kib`), per-arm
//!    `disk_bytes`, and structured interleaved null A/A `noise_floor_ns`.
//!
//! ## Native Rust Competitor Runner (`--competitor` / `GITPULSE_BENCH_COMPETITOR_TOOL`)
//!
//! Passing `--competitor <git-town|wt|gtr|plain-git|auto>` or setting
//! `GITPULSE_BENCH_COMPETITOR_TOOL` interleaves a local plain-Git OSS competitor
//! natively inside the same `interleave(cases, rounds, warmup)` schedule as the
//! core Waylode and plain-Git arms — with zero Node.js wrapper overhead and
//! identical `RUSAGE_SELF + RUSAGE_CHILDREN` CPU, RSS, and disk accounting.
//! Competitor rows are serialized under top-level `competitor_rows` (via
//! `Report::extend_competitor`) so `rows` stays strictly reserved for the 6 gated
//! core rows and `--strict-new` stays compatible.
//!
//! Optional `--competitor-json <path>` / `GITPULSE_BENCH_COMPETITOR_JSON` and
//! `--competitor-markdown <path>` / `GITPULSE_BENCH_COMPETITOR_MD` emit
//! `fleet_competitor_oss.json` and `fleet_competitor_oss.md` directly from the
//! single interleaved run.

mod common;
mod fleet_competitor;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::fixture::{count_git_processes, git, trust_repo};
use common::{
    cpu_delta_ms, cpu_snapshot, dir_size_bytes, host_snapshot, interleave,
    measure_null_aa_noise_floor_ns, process_rss_kib, Case, Report, Sample,
};
use fleet_competitor::{
    build_competitor_report_json, discover_fleet_oss_tools, run_competitor_landing,
    select_competitor_tool, write_competitor_reports,
};
use waylode_lib::engine::agent_bus::{
    register_or_update_lane, release_lane, scan_parallel_agent_radar, MAX_ACTIVE_LANES,
};
use waylode_lib::engine::cow_clone::CacheSelection;
use waylode_lib::engine::git_cli::{git_text, git_with_stdin};
use waylode_lib::engine::git_writer::{CommitSessionContext, GitWriter};
use waylode_lib::engine::land_queue::{LandError, LandQueueConfig, LandQueueRegistry, LandRequest};
use waylode_lib::engine::provenance::freshness_batch;
use waylode_lib::engine::worktree::add_worktree_cached;
use waylode_lib::insights::{collision_for_path, collision_risk};
use waylode_lib::procguard::LockedSpawn;

const FLEET_SIZES: [usize; 3] = [10, 50, 100];
const BASE_TIMESTAMP: i64 = 1_788_000_000;
const TARGET_BRANCH: &str = "fleet/target";

struct FleetArmFixture {
    _tmp: tempfile::TempDir,
    main: PathBuf,
    worktrees: Vec<PathBuf>,
    branch_names: Vec<String>,
    tip_shas: Vec<String>,
    base_sha: String,
    setup_steps: u64,
    setup_ms: f64,
    disk_bytes: u64,
}

impl FleetArmFixture {
    fn repo_str(&self) -> &str {
        self.main.to_str().expect("fixture path is UTF-8")
    }
}

fn copy_dir_recursive(src: &Path, dst: &Path) {
    std::fs::create_dir_all(dst).expect("create cache destination dir");
    for entry in std::fs::read_dir(src).expect("read cache source dir") {
        let entry = entry.expect("dir entry");
        let from = entry.path();
        let to = dst.join(entry.file_name());
        let ty = entry.file_type().expect("file type");
        if ty.is_dir() {
            copy_dir_recursive(&from, &to);
        } else if ty.is_file() {
            std::fs::copy(&from, &to).expect("copy cache file");
        }
    }
}

/// Initializes a hermetic anchor repository with `branches` same-second branches,
/// deterministic conflicting edits on `shared/hot_{0,1}.rs` for the conflicting
/// cohort (`i % 5 == 0` and `i % 5 == 1`), and an ignored `node_modules/` cache.
fn init_anchor_repo(
    tmp: &tempfile::TempDir,
    branches: usize,
    with_session_provenance: bool,
) -> (PathBuf, Vec<String>, Vec<String>, String) {
    let main = tmp.path().join("main");
    std::fs::create_dir_all(&main).expect("create main dir");

    git(&main, &["init", "-q", "-b", "main"]);
    git(&main, &["config", "user.name", "Fleet Bench"]);
    git(&main, &["config", "user.email", "fleet@example.com"]);
    git(&main, &["config", "commit.gpgsign", "false"]);
    git(&main, &["config", "gc.auto", "0"]);
    std::fs::write(
        main.join(".git/info/exclude"),
        ".devcouncil/\n.devmap/\n.gitpulse/\nnode_modules/\n",
    )
    .expect("write info/exclude");
    trust_repo(&main);

    // Build initial main + fleet/target commit and N concurrent branches in one fast-import.
    // Exact 80% clean / 20% conflicting cohort at every scale (10 -> 8/2, 50 -> 40/10, 100 -> 80/20):
    // - Branches 0 and 1 land baseline edits on `shared/hot_0.rs` and `shared/hot_1.rs`.
    // - The final 20% (`i >= clean_count`) edit the same lines of `shared/hot_{0,1}.rs`,
    //   producing deterministic 3-way merge conflicts in both arms.
    let conflict_count = (branches / 5).max(2);
    let clean_count = branches - conflict_count;
    let mut stream = String::with_capacity(branches * 640 + 4096);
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

    // Non-protected target ref for cumulative landing (reset to base_sha between samples).
    stream.push_str(&format!("reset refs/heads/{TARGET_BRANCH}\nfrom :1\n\n"));

    let mut branch_names = Vec::with_capacity(branches);
    let tip_shas = if with_session_provenance {
        git_with_stdin(&main, &["fast-import", "--quiet"], stream.as_bytes())
            .expect("fast-import fleet base");
        git(&main, &["checkout", "-q", "-f", "main"]);
        let base_sha = git(&main, &["rev-parse", "main"]).trim().to_string();

        // Create all N concurrent branch commits through production GitWriter session
        // wiring so deterministic refs/notes/gitpulse/sessions notes are recorded by
        // the real commit path rather than manual fixture seeding.
        let mut shas = Vec::with_capacity(branches);
        let repo_str = main.to_str().expect("utf-8 repo path");
        for i in 0..branches {
            let branch = format!("fleet/b{i:03}");
            git(&main, &["checkout", "-q", "-B", &branch, &base_sha]);
            std::fs::create_dir_all(main.join("lanes")).expect("create lanes dir");
            let lane_path = format!("lanes/lane_{i:03}.rs");
            let file_body =
                format!("pub fn lane_{i:03}_work() -> usize {{\n    {i} * 17 + 3\n}}\n");
            std::fs::write(main.join(&lane_path), file_body).expect("write lane file");
            let mut touched = vec![lane_path];
            if i == 0 || (i >= clean_count && i % 2 == 0) {
                let hot_body = format!(
                    "pub fn hot_symbol_0() -> usize {{\n    let base = {};\n    base + 1\n}}\n",
                    1_000 + i
                );
                std::fs::write(main.join("shared/hot_0.rs"), hot_body).expect("write hot_0 file");
                touched.push("shared/hot_0.rs".to_string());
            } else if i == 1 || (i >= clean_count && i % 2 == 1) {
                let hot_body = format!(
                    "pub fn hot_symbol_1() -> usize {{\n    let base = {};\n    base + 1\n}}\n",
                    2_000 + i
                );
                std::fs::write(main.join("shared/hot_1.rs"), hot_body).expect("write hot_1 file");
                touched.push("shared/hot_1.rs".to_string());
            }
            let msg = format!("feat(lane-{i:03}): concurrent agent work");
            let session = CommitSessionContext {
                session_id: format!("fleet-session-{branches}-{i:03}"),
                actor_kind: "agent".to_string(),
                transcript_path: None,
                summary: Some(format!("agent commit on {branch}")),
            };
            GitWriter::commit_files_with_session(repo_str, &msg, &touched, Some(&session))
                .expect("commit branch via production GitWriter session wiring");
            let sha = git(&main, &["rev-parse", "HEAD"]).trim().to_string();
            branch_names.push(branch);
            shas.push(sha);
        }
        git(&main, &["checkout", "-q", "-f", "main"]);
        shas
    } else {
        for i in 0..branches {
            let branch = format!("fleet/b{i:03}");
            let msg = format!("feat(lane-{i:03}): concurrent agent work\n");
            let file_body =
                format!("pub fn lane_{i:03}_work() -> usize {{\n    {i} * 17 + 3\n}}\n");
            stream.push_str(&format!(
                "commit refs/heads/{branch}\ncommitter Fleet Bench <fleet@example.com> {BASE_TIMESTAMP} +0000\ndata {}\n{msg}from :1\nM 100644 inline lanes/lane_{i:03}.rs\ndata {}\n{file_body}\n",
                msg.len(),
                file_body.len()
            ));
            if i == 0 || (i >= clean_count && i % 2 == 0) {
                let hot_body = format!(
                    "pub fn hot_symbol_0() -> usize {{\n    let base = {};\n    base + 1\n}}\n",
                    1_000 + i
                );
                stream.push_str(&format!(
                    "M 100644 inline shared/hot_0.rs\ndata {}\n{hot_body}\n",
                    hot_body.len()
                ));
            } else if i == 1 || (i >= clean_count && i % 2 == 1) {
                let hot_body = format!(
                    "pub fn hot_symbol_1() -> usize {{\n    let base = {};\n    base + 1\n}}\n",
                    2_000 + i
                );
                stream.push_str(&format!(
                    "M 100644 inline shared/hot_1.rs\ndata {}\n{hot_body}\n",
                    hot_body.len()
                ));
            }
            stream.push('\n');
            branch_names.push(branch);
        }

        git_with_stdin(&main, &["fast-import", "--quiet"], stream.as_bytes())
            .expect("fast-import fleet branches");
        git(&main, &["checkout", "-q", "-f", "main"]);
        branch_names
            .iter()
            .map(|branch| git(&main, &["rev-parse", branch]).trim().to_string())
            .collect()
    };

    // Seed a small ignored cache tree in the anchor checkout so `add_worktree_cached`
    // exercises CoW cache cloning and plain-Git performs the equivalent manual cache copy.
    let cache_dir = main.join("node_modules/fleet-cache");
    std::fs::create_dir_all(&cache_dir).expect("create ignored cache dir");
    std::fs::write(
        cache_dir.join("index.js"),
        "export const FLEET_CACHE_VERSION = 1;\n",
    )
    .expect("write ignored cache file");

    let base_sha = git(&main, &["rev-parse", "main"]).trim().to_string();

    (main, branch_names, tip_shas, base_sha)
}

/// Seeds dirty overlapping edits on `shared/hot_{0,1}.rs` across the conflicting
/// cohort's materialized worktrees so pre-land collision radar detects real contention.
fn seed_dirty_hot_edits(worktrees: &[PathBuf]) {
    for (i, wt_dir) in worktrees.iter().enumerate() {
        if i % 5 == 0 {
            std::fs::write(
                wt_dir.join("shared/hot_0.rs"),
                format!(
                    "pub fn hot_symbol_0() -> usize {{\n    let base = {};\n    base + 2\n}}\n",
                    10_000 + i
                ),
            )
            .expect("write dirty hot_0 edit");
        } else if i % 5 == 1 {
            std::fs::write(
                wt_dir.join("shared/hot_1.rs"),
                format!(
                    "pub fn hot_symbol_1() -> usize {{\n    let base = {};\n    base + 2\n}}\n",
                    20_000 + i
                ),
            )
            .expect("write dirty hot_1 edit");
        }
    }
}

/// Builds the Waylode arm fixture: materializes ALL `branches` worktrees via
/// `engine::worktree::add_worktree_cached` with `CacheSelection`.
fn build_waylode_fixture(branches: usize) -> FleetArmFixture {
    let started = Instant::now();
    let tmp = tempfile::Builder::new()
        .prefix(&format!("fleet-waylode-{branches}-"))
        .tempdir()
        .expect("create waylode fleet temp dir");
    let (main, branch_names, tip_shas, base_sha) = init_anchor_repo(&tmp, branches, true);
    let repo_str = main.to_str().expect("utf-8 repo path");
    let cache_selection = CacheSelection::unbounded_for_tests();

    let mut worktrees = Vec::with_capacity(branches);
    let mut setup_steps = 0u64;
    for (w, branch) in branch_names.iter().enumerate() {
        let wt_dir = tmp.path().join(format!("wt-{w:03}"));
        let wt_str = wt_dir.to_str().expect("utf-8 wt dir");
        add_worktree_cached(
            repo_str,
            wt_str,
            None,
            Some(branch),
            false,
            Some(&cache_selection),
            false,
        )
        .unwrap_or_else(|e| panic!("add_worktree_cached failed for {branch}: {e:?}"));
        trust_repo(&wt_dir);
        worktrees.push(wt_dir);
        setup_steps += 1;
    }
    assert_eq!(
        worktrees.len(),
        branches,
        "Waylode fixture must materialize all {branches} worktrees"
    );
    seed_dirty_hot_edits(&worktrees);

    let setup_ms = started.elapsed().as_secs_f64() * 1_000.0;
    let disk_bytes = dir_size_bytes(tmp.path());

    FleetArmFixture {
        _tmp: tmp,
        main,
        worktrees,
        branch_names,
        tip_shas,
        base_sha,
        setup_steps,
        setup_ms,
        disk_bytes,
    }
}

/// Builds the plain-Git arm fixture in a separate TempDir: materializes ALL `branches`
/// worktrees via `git worktree add` plus a manual recursive copy of the ignored cache.
fn build_plain_git_fixture(branches: usize) -> FleetArmFixture {
    let started = Instant::now();
    let tmp = tempfile::Builder::new()
        .prefix(&format!("fleet-plaingit-{branches}-"))
        .tempdir()
        .expect("create plain-git fleet temp dir");
    let (main, branch_names, tip_shas, base_sha) = init_anchor_repo(&tmp, branches, false);
    let anchor_cache = main.join("node_modules");

    let mut worktrees = Vec::with_capacity(branches);
    let mut setup_steps = 0u64;
    for (w, branch) in branch_names.iter().enumerate() {
        let wt_dir = tmp.path().join(format!("wt-{w:03}"));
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
        setup_steps += 1;
        copy_dir_recursive(&anchor_cache, &wt_dir.join("node_modules"));
        setup_steps += 1;
        trust_repo(&wt_dir);
        worktrees.push(wt_dir);
    }
    assert_eq!(
        worktrees.len(),
        branches,
        "Plain-Git fixture must materialize all {branches} worktrees"
    );
    seed_dirty_hot_edits(&worktrees);

    let setup_ms = started.elapsed().as_secs_f64() * 1_000.0;
    let disk_bytes = dir_size_bytes(tmp.path());

    FleetArmFixture {
        _tmp: tmp,
        main,
        worktrees,
        branch_names,
        tip_shas,
        base_sha,
        setup_steps,
        setup_ms,
        disk_bytes,
    }
}

fn reset_target_ref(main: &Path, base_sha: &str) {
    let target_ref = format!("refs/heads/{TARGET_BRANCH}");
    git(main, &["update-ref", &target_ref, base_sha]);
}

struct WaylodeOutcome {
    elapsed: Duration,
    cpu_ms: Option<f64>,
    attributed_commits: u64,
    collisions_caught_before_landing: u64,
    lanes_updated: u64,
    landed_branches: u64,
    lost_or_conflicting_work: u64,
}

fn run_waylode_arm(fixture: &FleetArmFixture) -> WaylodeOutcome {
    let repo = fixture.repo_str();
    let n = fixture.branch_names.len();

    // Reset target ref and construct a fresh LandQueueRegistry OUTSIDE the timed span.
    reset_target_ref(&fixture.main, &fixture.base_sha);
    let config = LandQueueConfig {
        // Room for all `n` requests to join one batch, which closes as soon as the
        // last one does. A host too slow for a short window splits them, and every
        // extra batch starts more git processes, so the counter would vary.
        window: Duration::from_secs(5),
        initial_max_size: n,
        hard_cap: n,
        speculative_train_enabled: false,
        speculative_lookahead: false,
        ..LandQueueConfig::default()
    };
    let registry = Arc::new(LandQueueRegistry::new(config));

    let cpu_before = cpu_snapshot();
    let started = Instant::now();

    // 1. Honest session attribution read over all N branch tips (no synthetic note pre-seeding).
    let rows = freshness_batch(repo, &fixture.tip_shas, Some("main"));
    assert_eq!(
        rows.len(),
        n,
        "every branch tip must return a provenance row"
    );
    let attributed_commits = rows
        .iter()
        .filter(|row| row.session_basis == "recorded_note")
        .count() as u64;

    // 2. agent_bus lane updates across all N materialized worktrees (bounded to MAX_ACTIVE_LANES).
    let mut lanes_updated = 0u64;
    for (i, branch) in fixture.branch_names.iter().enumerate() {
        if i >= MAX_ACTIVE_LANES {
            let old_agent = format!("fleet-agent-{:03}", i - MAX_ACTIVE_LANES);
            let _ = release_lane(repo, &old_agent);
        }
        let agent_id = format!("fleet-agent-{i:03}");
        let claimed = if i % 5 == 0 {
            vec!["shared/hot_0.rs".to_string()]
        } else if i % 5 == 1 {
            vec!["shared/hot_1.rs".to_string()]
        } else {
            vec![format!("lanes/lane_{i:03}.rs")]
        };
        let wt = fixture.worktrees.get(i).and_then(|p| p.to_str());
        register_or_update_lane(repo, &agent_id, branch, wt, &[], &claimed, &[])
            .expect("register_or_update_lane");
        lanes_updated += 1;
    }

    // 3. Pre-land collision radar: porcelain path scan + entity enrichment + agent_bus radar.
    let risk = collision_risk(repo);
    let radar = scan_parallel_agent_radar(repo).expect("scan_parallel_agent_radar");
    let mut entity_collisions = 0u64;
    for item in &risk.items {
        let enriched = collision_for_path(repo, &item.path, None);
        if !enriched.items.is_empty() {
            entity_collisions += 1;
        }
    }
    let collisions_caught_before_landing = (risk.items.len() as u64)
        .max(entity_collisions)
        .max(radar.claim_conflicts.len() as u64);
    assert!(
        collisions_caught_before_landing > 0,
        "fixture seeds overlapping hot files so collision radar must catch > 0 collisions"
    );

    // 4. Real cumulative landing via LandQueueRegistry::submit_batch onto fleet/target.
    let requests: Vec<LandRequest> = fixture
        .branch_names
        .iter()
        .zip(&fixture.tip_shas)
        .map(|(branch, sha)| {
            let mut req = LandRequest::new(&fixture.main, branch, TARGET_BRANCH, sha);
            req.verify_in_scratch = false;
            req
        })
        .collect();
    let outcomes = registry.submit_batch(requests);
    assert_eq!(outcomes.len(), n);

    let mut landed_branches = 0u64;
    let mut lost_or_conflicting_work = 0u64;
    for result in outcomes {
        match result {
            Ok(_) => landed_branches += 1,
            Err(LandError::Conflict { .. }) => lost_or_conflicting_work += 1,
            Err(other) => panic!("unexpected LandQueue error in fleet benchmark: {other}"),
        }
    }
    assert!(
        landed_branches > 0,
        "Waylode LandQueue must land clean branches"
    );
    assert!(
        lost_or_conflicting_work > 0,
        "Waylode LandQueue must detect seeded merge conflicts"
    );

    // Release remaining active lanes so subsequent samples start clean.
    let start_cleanup = n.saturating_sub(MAX_ACTIVE_LANES);
    for i in start_cleanup..n {
        let _ = release_lane(repo, &format!("fleet-agent-{i:03}"));
    }

    let elapsed = started.elapsed();
    let cpu_ms = cpu_delta_ms(cpu_before, cpu_snapshot());

    WaylodeOutcome {
        elapsed,
        cpu_ms,
        attributed_commits,
        collisions_caught_before_landing,
        lanes_updated,
        landed_branches,
        lost_or_conflicting_work,
    }
}

struct PlainGitOutcome {
    elapsed: Duration,
    cpu_ms: Option<f64>,
    collisions_caught_before_landing: u64,
    landed_branches: u64,
    lost_or_conflicting_work: u64,
    git_processes: u64,
}

fn run_plain_git_arm(fixture: &FleetArmFixture) -> PlainGitOutcome {
    let n = fixture.branch_names.len();
    let target_ref = format!("refs/heads/{TARGET_BRANCH}");

    // Reset target ref OUTSIDE the timed span.
    reset_target_ref(&fixture.main, &fixture.base_sha);

    let cpu_before = cpu_snapshot();
    let started = Instant::now();
    let mut git_processes = 0u64;

    // 1. Enumerate all materialized worktrees.
    let wt_list =
        git_text(&fixture.main, &["worktree", "list", "--porcelain"]).expect("git worktree list");
    git_processes += 1;
    let listed_worktrees = wt_list
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count();
    assert!(
        listed_worktrees > n,
        "plain-Git fixture must list main + all {n} linked worktrees (got {listed_worktrees})"
    );

    // 2. Sequential cumulative landing onto refs/heads/fleet/target using plain Git.
    let mut current_tip = fixture.base_sha.clone();
    let mut landed_branches = 0u64;
    let mut lost_or_conflicting_work = 0u64;
    for (branch, sha) in fixture.branch_names.iter().zip(&fixture.tip_shas) {
        let merge_out = std::process::Command::new("git")
            .args([
                "merge-tree",
                "--write-tree",
                "--no-messages",
                &current_tip,
                sha,
            ])
            .current_dir(&fixture.main)
            .output_locked()
            .expect("spawn git merge-tree");
        git_processes += 1;
        if merge_out.status.success() {
            let stdout = String::from_utf8_lossy(&merge_out.stdout);
            let tree_oid = stdout
                .lines()
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .expect("tree oid from clean merge-tree");
            let msg = format!("merge {branch} into {TARGET_BRANCH}");
            let commit_out = std::process::Command::new("git")
                .args([
                    "commit-tree",
                    tree_oid,
                    "-p",
                    &current_tip,
                    "-p",
                    sha,
                    "-m",
                    &msg,
                ])
                .current_dir(&fixture.main)
                .env("GIT_AUTHOR_NAME", "Fleet Bench")
                .env("GIT_AUTHOR_EMAIL", "fleet@example.com")
                .env("GIT_COMMITTER_NAME", "Fleet Bench")
                .env("GIT_COMMITTER_EMAIL", "fleet@example.com")
                .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
                .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
                .output_locked()
                .expect("spawn git commit-tree");
            git_processes += 1;
            assert!(
                commit_out.status.success(),
                "git commit-tree failed: {}",
                String::from_utf8_lossy(&commit_out.stderr)
            );
            let new_tip = String::from_utf8_lossy(&commit_out.stdout)
                .trim()
                .to_string();
            git(
                &fixture.main,
                &["update-ref", &target_ref, &new_tip, &current_tip],
            );
            git_processes += 1;
            current_tip = new_tip;
            landed_branches += 1;
        } else {
            lost_or_conflicting_work += 1;
        }
    }
    assert!(
        landed_branches > 0,
        "plain-Git arm must land clean branches"
    );
    assert!(
        lost_or_conflicting_work > 0,
        "plain-Git arm must encounter seeded merge conflicts"
    );

    let elapsed = started.elapsed();
    let cpu_ms = cpu_delta_ms(cpu_before, cpu_snapshot());

    PlainGitOutcome {
        elapsed,
        cpu_ms,
        collisions_caught_before_landing: 0,
        landed_branches,
        lost_or_conflicting_work,
        git_processes,
    }
}

#[derive(serde::Deserialize)]
struct CompetitorAdapterResult {
    setup_steps: u64,
    time_to_merged_ms: f64,
    landed_branches: u64,
    lost_or_conflicting_work: u64,
    collisions_caught_before_landing: u64,
    cpu_ms: f64,
    rss_kib: f64,
    disk_bytes: f64,
}

#[derive(Default)]
struct CompetitorOpts {
    tool: Option<String>,
    json_path: Option<PathBuf>,
    markdown_path: Option<PathBuf>,
    legacy_cmd: Option<String>,
}

impl CompetitorOpts {
    fn from_args_and_env() -> Self {
        let mut tool = None;
        let mut json_path = None;
        let mut markdown_path = None;
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--competitor" | "--tool" => tool = args.next(),
                "--competitor-json" => json_path = args.next().map(PathBuf::from),
                "--competitor-markdown" | "--competitor-md" => {
                    markdown_path = args.next().map(PathBuf::from)
                }
                _ => {}
            }
        }
        if tool.is_none() {
            tool = std::env::var("GITPULSE_BENCH_COMPETITOR_TOOL")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }
        if json_path.is_none() {
            json_path = std::env::var_os("GITPULSE_BENCH_COMPETITOR_JSON")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
        }
        if markdown_path.is_none() {
            markdown_path = std::env::var_os("GITPULSE_BENCH_COMPETITOR_MD")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from);
        }
        let legacy_cmd = std::env::var("GITPULSE_BENCH_COMPETITOR_CMD")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        Self {
            tool,
            json_path,
            markdown_path,
            legacy_cmd,
        }
    }
}

fn main() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let run_started = Instant::now();
    let host_start = host_snapshot();
    // A program outside the crate cannot mark a landing as Waylode's own, so a
    // Manvi on this machine would judge it as anyone's commands and refuse it.
    // Measured without one, so the rows mean the same on every machine.
    let env_serial = common::env::env_serial();
    let _without_manvi = common::env::bind_env(&env_serial)
        .set(
            "WAYLODE_MANVI_BIN",
            std::env::temp_dir().join("no-manvi-for-this-bench"),
        )
        .remove("GITPULSE_MANVI_BIN");
    let mut report = Report::new("fleet_coordination");
    report.note("gate: measured without a Manvi");
    let rounds = report.opts.samples(5);
    let warmup = report.opts.warmup(1);
    let comp_opts = CompetitorOpts::from_args_and_env();

    let (tools_detected, native_competitor) = if let Some(ref requested) = comp_opts.tool {
        let detected = discover_fleet_oss_tools();
        let selected = select_competitor_tool(requested, &detected).unwrap_or_else(|e| {
            panic!("invalid fleet competitor configuration: {e}");
        });
        report.note(format!(
            "competitor: native Rust runner tool={} (requested={}, fallback={})",
            selected.tool.as_str(),
            selected.requested,
            selected.fallback
        ));
        (detected, Some(selected))
    } else {
        (Vec::new(), None)
    };
    let legacy_competitor_cmd = if native_competitor.is_none() {
        comp_opts.legacy_cmd.clone()
    } else {
        None
    };

    struct ScalePair {
        branches: usize,
        waylode: FleetArmFixture,
        plain_git: FleetArmFixture,
        noise_floor_ns: f64,
    }

    let scales: Vec<ScalePair> = FLEET_SIZES
        .iter()
        .map(|&n| {
            let waylode = build_waylode_fixture(n);
            let plain_git = build_plain_git_fixture(n);
            let noise_floor_ns = measure_null_aa_noise_floor_ns(
                || {
                    let _ = git_text(&plain_git.main, &["rev-parse", "HEAD"])
                        .expect("null A/A rev-parse");
                },
                rounds,
                warmup,
            )
            .max(1.0);
            report.note(format!(
                "fixture_{n}_branches: waylode(wt={}, setup={:.1}ms, steps={}, disk_bytes={}) \
                 plain_git(wt={}, setup={:.1}ms, steps={}, disk_bytes={}) noise_floor_ms={:.3}",
                waylode.worktrees.len(),
                waylode.setup_ms,
                waylode.setup_steps,
                waylode.disk_bytes,
                plain_git.worktrees.len(),
                plain_git.setup_ms,
                plain_git.setup_steps,
                plain_git.disk_bytes,
                noise_floor_ns / 1_000_000.0
            ));
            ScalePair {
                branches: n,
                waylode,
                plain_git,
                noise_floor_ns,
            }
        })
        .collect();

    // Measure deterministic git process counts for Waylode in one untimed pass.
    let mut waylode_git_procs: Vec<u64> = Vec::with_capacity(scales.len());
    for pair in &scales {
        let (_, w_procs) = count_git_processes(|| run_waylode_arm(&pair.waylode));
        waylode_git_procs.push(w_procs);
    }

    // Build interleaved cases across all 10, 50, and 100-branch Waylode, plain-Git,
    // and (when configured) local plain-Git OSS competitor arms in one schedule.
    let has_competitor = native_competitor.is_some() || legacy_competitor_cmd.is_some();
    let cases_per_scale = if has_competitor { 3 } else { 2 };
    let mut cases: Vec<Case<'_>> = Vec::with_capacity(scales.len() * cases_per_scale);
    for (idx, pair) in scales.iter().enumerate() {
        let n = pair.branches;
        let w_procs = waylode_git_procs[idx];
        let branches_u64 = n as u64;
        let noise_floor_ns = pair.noise_floor_ns;
        let w_disk = dir_size_bytes(pair.waylode._tmp.path()) as f64;
        let p_disk = dir_size_bytes(pair.plain_git._tmp.path()) as f64;
        let w_setup_steps = pair.waylode.setup_steps;
        let p_setup_steps = pair.plain_git.setup_steps;
        let w_setup_ms = pair.waylode.setup_ms;
        let p_setup_ms = pair.plain_git.setup_ms;
        let w_worktrees = pair.waylode.worktrees.len() as u64;
        let p_worktrees = pair.plain_git.worktrees.len() as u64;

        cases.push(Case::new(format!("waylode_{n}_branches"), move || {
            let o = run_waylode_arm(&pair.waylode);
            Sample::default()
                .elapsed(o.elapsed)
                .counter("branches", branches_u64)
                .counter("worktrees", w_worktrees)
                .counter("setup_steps", w_setup_steps)
                .counter("attributed_commits", o.attributed_commits)
                .counter(
                    "collisions_caught_before_landing",
                    o.collisions_caught_before_landing,
                )
                .counter("lanes_updated", o.lanes_updated)
                .counter("landed_branches", o.landed_branches)
                .counter("lost_or_conflicting_work", o.lost_or_conflicting_work)
                .counter("git_processes", w_procs)
                .metric("setup_ms", w_setup_ms)
                .metric_if_measured("cpu_ms", o.cpu_ms)
                .metric_if_measured("rss_kib", process_rss_kib())
                .metric("disk_bytes", w_disk)
                .metric("noise_floor_ns", noise_floor_ns)
        }));

        cases.push(Case::new(format!("plain_git_{n}_branches"), move || {
            let o = run_plain_git_arm(&pair.plain_git);
            Sample::default()
                .elapsed(o.elapsed)
                .counter("branches", branches_u64)
                .counter("worktrees", p_worktrees)
                .counter("setup_steps", p_setup_steps)
                .counter(
                    "collisions_caught_before_landing",
                    o.collisions_caught_before_landing,
                )
                .counter("landed_branches", o.landed_branches)
                .counter("lost_or_conflicting_work", o.lost_or_conflicting_work)
                .counter("git_processes", o.git_processes)
                .metric("setup_ms", p_setup_ms)
                .metric_if_measured("cpu_ms", o.cpu_ms)
                .metric_if_measured("rss_kib", process_rss_kib())
                .metric("disk_bytes", p_disk)
                .metric("noise_floor_ns", noise_floor_ns)
        }));

        if let Some(ref selection) = native_competitor {
            let tool = selection.tool;
            let tool_slug = tool.slug();
            let base_sha = pair.plain_git.base_sha.clone();
            let main_dir = pair.plain_git.main.clone();
            cases.push(
                Case::new(format!("competitor_{tool_slug}_{n}_branches"), move || {
                    reset_target_ref(&main_dir, &base_sha);
                    let o = run_competitor_landing(&main_dir, n, TARGET_BRANCH, tool);
                    Sample::default()
                        .elapsed(o.elapsed)
                        .counter("branches", branches_u64)
                        .counter("worktrees", p_worktrees)
                        .counter("setup_steps", o.setup_steps)
                        .counter("landed_branches", o.landed_branches)
                        .counter("lost_or_conflicting_work", o.lost_or_conflicting_work)
                        .counter(
                            "collisions_caught_before_landing",
                            o.collisions_caught_before_landing,
                        )
                        .metric_if_measured("cpu_ms", o.cpu_ms)
                        .metric_if_measured("rss_kib", o.rss_kib)
                        .metric("disk_bytes", o.disk_bytes as f64)
                        .metric("noise_floor_ns", noise_floor_ns)
                })
                .ungated(),
            );
        } else if let Some(ref cmd) = legacy_competitor_cmd {
            let cmd_clone = cmd.clone();
            let repo = pair.plain_git.repo_str().to_string();
            let base_sha = pair.plain_git.base_sha.clone();
            let main_dir = pair.plain_git.main.clone();
            let branches_arg = n.to_string();
            cases.push(
                Case::new(format!("competitor_{n}_branches"), move || {
                    reset_target_ref(&main_dir, &base_sha);
                    let mut parts = cmd_clone.split_whitespace();
                    let program = parts
                        .next()
                        .expect("GITPULSE_BENCH_COMPETITOR_CMD must not be empty");
                    let extra_args: Vec<&str> = parts.collect();
                    let cpu_before = cpu_snapshot();
                    let started = Instant::now();
                    let out = std::process::Command::new(program)
                        .args(&extra_args)
                        .args([
                            "--adapter",
                            "--repo",
                            &repo,
                            "--branches",
                            &branches_arg,
                            "--target",
                            TARGET_BRANCH,
                        ])
                        .output_locked()
                        .expect("spawn GITPULSE_BENCH_COMPETITOR_CMD");
                    let wall = started.elapsed();
                    let fallback_cpu_ms = cpu_delta_ms(cpu_before, cpu_snapshot());
                    assert!(
                        out.status.success(),
                        "competitor command failed: {}",
                        String::from_utf8_lossy(&out.stderr)
                    );
                    let parsed: CompetitorAdapterResult = serde_json::from_slice(&out.stdout)
                        .unwrap_or_else(|e| {
                            panic!(
                                "GITPULSE_BENCH_COMPETITOR_CMD must emit adapter JSON ({e}); stdout={}",
                                String::from_utf8_lossy(&out.stdout)
                            )
                        });
                    let elapsed = if parsed.time_to_merged_ms > 0.0 {
                        Duration::from_secs_f64(parsed.time_to_merged_ms / 1_000.0)
                    } else {
                        wall
                    };
                    // Always prefer RUSAGE_CHILDREN accounting when it exceeds
                    // a parent-only adapter figure, which alone is no measurement.
                    let cpu_ms = fallback_cpu_ms.map(|ms| ms.max(parsed.cpu_ms));
                    let rss_kib = if parsed.rss_kib > 0.0 {
                        Some(parsed.rss_kib)
                    } else {
                        process_rss_kib()
                    };
                    let disk_bytes = if parsed.disk_bytes > 0.0 {
                        parsed.disk_bytes
                    } else {
                        p_disk
                    };
                    Sample::default()
                        .elapsed(elapsed)
                        .counter("branches", branches_u64)
                        .counter("setup_steps", parsed.setup_steps)
                        .counter("landed_branches", parsed.landed_branches)
                        .counter("lost_or_conflicting_work", parsed.lost_or_conflicting_work)
                        .counter(
                            "collisions_caught_before_landing",
                            parsed.collisions_caught_before_landing,
                        )
                        .metric_if_measured("cpu_ms", cpu_ms)
                        .metric_if_measured("rss_kib", rss_kib)
                        .metric("disk_bytes", disk_bytes)
                        .metric("noise_floor_ns", noise_floor_ns)
                })
                .ungated(),
            );
        }
    }

    let all_rows = interleave(cases, rounds, warmup);
    let (comp_rows, core_rows): (Vec<_>, Vec<_>) = all_rows
        .into_iter()
        .partition(|row| row.name.starts_with("competitor_"));

    if let Some(ref selection) = native_competitor {
        if comp_opts.json_path.is_some() || comp_opts.markdown_path.is_some() {
            let waylode_refs: Vec<_> = core_rows
                .iter()
                .filter(|r| r.name.starts_with("waylode_"))
                .collect();
            let comp_refs: Vec<_> = comp_rows.iter().collect();
            let comp_report = build_competitor_report_json(
                &FLEET_SIZES,
                report.opts.smoke,
                run_started.elapsed().as_secs_f64(),
                selection,
                &tools_detected,
                &waylode_refs,
                &comp_refs,
                host_start,
            );
            write_competitor_reports(
                comp_opts.json_path.as_deref(),
                comp_opts.markdown_path.as_deref(),
                &comp_report,
            );
        }
    }

    report.extend(core_rows);
    if !comp_rows.is_empty() {
        report.extend_competitor(comp_rows);
    }

    report.finish();
}
