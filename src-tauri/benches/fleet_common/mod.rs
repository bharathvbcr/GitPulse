// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Shared hermetic fixture builders and arm runners for `fleet_coordination`
//! (unthrottled micro-benchmark) and `fleet_coordination_production`
//! (production `SpawnGate` + `verify_in_scratch = true`).

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::common::fixture::{git, trust_repo};
use crate::common::{cpu_delta_ms, cpu_snapshot, dir_size_bytes};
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

pub const FLEET_SIZES: [usize; 3] = [10, 50, 100];
pub const BASE_TIMESTAMP: i64 = 1_788_000_000;
pub const TARGET_BRANCH: &str = "fleet/target";

const VERIFY_CI_TOML: &str = "\
[[steps]]
name = \"verify\"
program = \"make\"
args = [\"verify\"]
";

const VERIFY_MAKEFILE: &str = "\
.PHONY: verify
verify:
\t@test -f shared/hot_0.rs && test -f shared/hot_1.rs
";

pub struct FleetArmFixture {
    pub _tmp: tempfile::TempDir,
    pub main: PathBuf,
    pub worktrees: Vec<PathBuf>,
    pub branch_names: Vec<String>,
    pub tip_shas: Vec<String>,
    pub base_sha: String,
    pub setup_steps: u64,
    pub setup_ms: f64,
    pub disk_bytes: u64,
}

impl FleetArmFixture {
    pub fn repo_str(&self) -> &str {
        self.main.to_str().expect("fixture path is UTF-8")
    }
}

pub fn copy_dir_recursive(src: &Path, dst: &Path) {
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
/// cohort (`i >= clean_count`), and an ignored `node_modules/` cache.
///
/// When `with_verify_hook` is `true`, commits a deterministic local
/// `.waylode/ci.toml` + `Makefile` (`make verify`) hook into the base commit so
/// `LandRequest::verify_in_scratch = true` runs real scratch-worktree
/// verification against every candidate batch.
pub fn init_anchor_repo(
    tmp: &tempfile::TempDir,
    branches: usize,
    with_session_provenance: bool,
    with_verify_hook: bool,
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
    if with_verify_hook {
        stream.push_str(&format!(
            "M 100644 inline .waylode/ci.toml\ndata {}\n{VERIFY_CI_TOML}\n",
            VERIFY_CI_TOML.len()
        ));
        stream.push_str(&format!(
            "M 100644 inline Makefile\ndata {}\n{VERIFY_MAKEFILE}\n",
            VERIFY_MAKEFILE.len()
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
pub fn seed_dirty_hot_edits(worktrees: &[PathBuf]) {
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
pub fn build_waylode_fixture(branches: usize, with_verify_hook: bool) -> FleetArmFixture {
    let started = Instant::now();
    let tmp = tempfile::Builder::new()
        .prefix(&format!("fleet-waylode-{branches}-"))
        .tempdir()
        .expect("create waylode fleet temp dir");
    let (main, branch_names, tip_shas, base_sha) =
        init_anchor_repo(&tmp, branches, true, with_verify_hook);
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
            None,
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
pub fn build_plain_git_fixture(branches: usize) -> FleetArmFixture {
    let started = Instant::now();
    let tmp = tempfile::Builder::new()
        .prefix(&format!("fleet-plaingit-{branches}-"))
        .tempdir()
        .expect("create plain-git fleet temp dir");
    let (main, branch_names, tip_shas, base_sha) = init_anchor_repo(&tmp, branches, false, false);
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

pub fn reset_target_ref(main: &Path, base_sha: &str) {
    let target_ref = format!("refs/heads/{TARGET_BRANCH}");
    git(main, &["update-ref", &target_ref, base_sha]);
}

pub struct WaylodeOutcome {
    pub elapsed: Duration,
    pub cpu_ms: Option<f64>,
    pub attributed_commits: u64,
    pub collisions_caught_before_landing: u64,
    pub lanes_updated: u64,
    pub landed_branches: u64,
    pub lost_or_conflicting_work: u64,
}

pub fn run_waylode_arm(fixture: &FleetArmFixture, verify_in_scratch: bool) -> WaylodeOutcome {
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
            req.verify_in_scratch = verify_in_scratch;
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

pub struct PlainGitOutcome {
    pub elapsed: Duration,
    pub cpu_ms: Option<f64>,
    pub collisions_caught_before_landing: u64,
    pub landed_branches: u64,
    pub lost_or_conflicting_work: u64,
    pub git_processes: u64,
}

pub fn run_plain_git_arm(fixture: &FleetArmFixture) -> PlainGitOutcome {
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
