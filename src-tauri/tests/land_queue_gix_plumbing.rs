// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Regression test for 50-branch `LandQueue` batch landing under production
//! `SpawnGate` limits (`SPAWN_BURST = 192`, `SPAWN_PER_SEC = 8`).
//!
//! Integration tests link `waylode_lib` with `cfg(test) == false`, so the
//! process-wide `SpawnGate` runs with its real production rate limits rather
//! than the unlimited unit-test gate. Before moving `LandQueue` plumbing
//! in-process with `gix`, a 50-branch batch spawned > 500 `git` subprocesses,
//! exhausting the 192-token burst and stalling for > 40 seconds.

mod common;
#[path = "common/manvi_gate.rs"]
mod manvi_gate;

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use waylode_lib::engine::land_queue::{LandError, LandQueueConfig, LandQueueRegistry, LandRequest};
use waylode_lib::procguard::LockedSpawn;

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

fn create_branch_commit(
    repo: &Path,
    base_oid: &str,
    base_tree: &str,
    idx: usize,
) -> (String, String) {
    let branch = format!("agent/lane-{idx:03}");
    let file_name = format!("lane_{idx:03}.txt");

    let mut hash_child = Command::new("git")
        .current_dir(repo)
        .args(["hash-object", "-w", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_locked()
        .expect("spawn hash-object");
    writeln!(hash_child.stdin.as_mut().unwrap(), "lane {idx} change").unwrap();
    let hash_out = hash_child.wait_with_output().expect("wait hash-object");
    assert!(hash_out.status.success());
    let blob_oid = String::from_utf8_lossy(&hash_out.stdout).trim().to_string();

    let ls_base = git(repo, &["ls-tree", base_tree]);
    let tree_input = format!("{ls_base}\n100644 blob {blob_oid}\t{file_name}\n");
    let mut mktree_child = Command::new("git")
        .current_dir(repo)
        .args(["mktree"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_locked()
        .expect("spawn mktree");
    mktree_child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(tree_input.as_bytes())
        .unwrap();
    let mktree_out = mktree_child.wait_with_output().expect("wait mktree");
    assert!(mktree_out.status.success());
    let tree_oid = String::from_utf8_lossy(&mktree_out.stdout)
        .trim()
        .to_string();

    let commit_oid = git(
        repo,
        &[
            "commit-tree",
            &tree_oid,
            "-p",
            base_oid,
            "-m",
            &format!("lane {idx}"),
        ],
    );
    git(
        repo,
        &["update-ref", &format!("refs/heads/{branch}"), &commit_oid],
    );
    (branch, commit_oid)
}

static TEST_SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct GitConfigGuard {
    path: std::path::PathBuf,
    prev: String,
}

impl Drop for GitConfigGuard {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.path, &self.prev);
    }
}

#[test]
fn fifty_branch_batch_under_production_spawn_gate_stays_below_burst_without_pacing_stalls() {
    let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if !manvi_gate::runs_without_manvi(
        "fifty_branch_batch_under_production_spawn_gate_stays_below_burst_without_pacing_stalls",
    ) {
        return;
    }
    let home = std::path::PathBuf::from(std::env::var_os("HOME").expect("hermetic HOME"));
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();

    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Waylode Regression"]);
    git(&repo, &["config", "user.email", "regression@waylode.dev"]);
    git(&repo, &["config", "core.hooksPath", ".git/hooks"]);
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "initial"]);

    let preview =
        waylode_lib::repository_trust::inspect(repo.to_str().unwrap()).expect("inspect trust");
    waylode_lib::repository_trust::grant(repo.to_str().unwrap(), &preview.identity, true)
        .expect("grant trust");

    let base_oid = git(&repo, &["rev-parse", "refs/heads/main"]);
    let base_tree = git(&repo, &["rev-parse", "refs/heads/main^{tree}"]);
    const TARGET_BRANCH: &str = "fleet/target";
    git(
        &repo,
        &[
            "update-ref",
            &format!("refs/heads/{TARGET_BRANCH}"),
            &base_oid,
        ],
    );

    const BRANCHES: usize = 50;
    let mut branch_commits = Vec::with_capacity(BRANCHES);
    for i in 0..BRANCHES {
        branch_commits.push(create_branch_commit(&repo, &base_oid, &base_tree, i));
    }

    // Enable git trace2 event logging in the hermetic global config right before
    // submitting the batch so we count every git subprocess spawned by LandQueue.
    let trace_log = tmp.path().join("trace2-land-queue.json");
    let _ = std::fs::remove_file(&trace_log);
    let gitconfig = home.join(".gitconfig");
    let prev_cfg = std::fs::read_to_string(&gitconfig).unwrap_or_default();
    let cfg_guard = GitConfigGuard {
        path: gitconfig.clone(),
        prev: prev_cfg.clone(),
    };
    std::fs::write(
        &gitconfig,
        format!(
            "{prev_cfg}\n[trace2]\n\teventTarget = {}\n",
            common::env::git_config_value(&trace_log.to_string_lossy())
        ),
    )
    .expect("write trace2 config");

    let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig {
        window: Duration::from_millis(50),
        initial_max_size: BRANCHES,
        hard_cap: BRANCHES,
        speculative_train_enabled: false,
        speculative_lookahead: false,
        ..LandQueueConfig::default()
    }));

    let requests: Vec<LandRequest> = branch_commits
        .into_iter()
        .map(|(branch, sha)| {
            let mut req = LandRequest::new(&repo, branch, TARGET_BRANCH, sha);
            req.verify_in_scratch = false;
            req
        })
        .collect();

    let started = Instant::now();
    let outcomes = registry.submit_batch(requests);
    let elapsed = started.elapsed();

    // Restore global config before running verification git commands.
    drop(cfg_guard);

    let mut landed = 0usize;
    for outcome in outcomes {
        match outcome {
            Ok(_) => landed += 1,
            Err(err) => panic!("50-branch batch failed unexpectedly: {err}"),
        }
    }
    assert_eq!(landed, BRANCHES, "all 50 branches must land cleanly");

    let trace_text = std::fs::read_to_string(&trace_log).unwrap_or_default();
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut git_spawns = 0usize;
    for line in trace_text.lines() {
        if line.contains("\"event\":\"start\"") {
            git_spawns += 1;
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
                let argv = v
                    .get("argv")
                    .and_then(|a| a.as_array())
                    .map(|arr| {
                        let strs: Vec<&str> = arr.iter().filter_map(|x| x.as_str()).collect();
                        let mut i = 1;
                        while i + 1 < strs.len() && (strs[i] == "-c" || strs[i] == "-C") {
                            i += 2;
                        }
                        strs[i..]
                            .iter()
                            .take(3)
                            .copied()
                            .collect::<Vec<_>>()
                            .join(" ")
                    })
                    .unwrap_or_else(|| "<unknown>".to_string());
                *counts.entry(argv).or_insert(0) += 1;
            }
        }
    }
    eprintln!(
        "[land_queue_gix_plumbing] 50 branches landed in {:?} with {} git spawns; breakdown={:?}",
        elapsed, git_spawns, counts
    );

    // Production SpawnGate burst ceiling is 192 tokens; O(1) batch plumbing must
    // stay well below both 30 processes and the 192-token burst ceiling.
    // Git before 2.49 answers a merge stream only once it is closed, so there
    // each branch adds one merge process.
    let version = Command::new("git")
        .arg("version")
        .output_locked()
        .expect("git version");
    let version = String::from_utf8_lossy(&version.stdout).into_owned();
    let numbers: Vec<u32> = version
        .split(|c: char| !c.is_ascii_digit())
        .filter_map(|part| part.parse().ok())
        .collect();
    let budget = if (numbers[0], numbers[1]) >= (2, 49) {
        30
    } else {
        30 + BRANCHES
    };
    assert!(
        git_spawns > 0 && git_spawns < budget,
        "expected < {budget} git spawns for 50-branch batch (strictly below SPAWN_BURST=192), got {git_spawns} (elapsed={elapsed:?})"
    );
    assert!(
        elapsed < common::env::coverage_relaxed(Duration::from_secs(15)),
        "50-branch batch hit a rate-limit pacing stall: elapsed={elapsed:?}, git_spawns={git_spawns}"
    );

    // Every in-process commit migrated into the repository must pass `git fsck --strict`.
    let fsck = Command::new("git")
        .current_dir(&repo)
        .args(["fsck", "--strict"])
        .output_locked()
        .expect("spawn git fsck");
    assert!(
        fsck.status.success(),
        "git fsck --strict failed: {}",
        String::from_utf8_lossy(&fsck.stderr)
    );
}

#[test]
fn fallbacks_for_shallow_replace_and_gpgsign_land_cleanly() {
    let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if !manvi_gate::runs_without_manvi("fallbacks_for_shallow_replace_and_gpgsign_land_cleanly") {
        return;
    }
    for mode in ["shallow", "replace", "gpgsign"] {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();

        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.name", "Waylode Fallback"]);
        git(&repo, &["config", "user.email", "fallback@waylode.dev"]);
        git(&repo, &["config", "core.hooksPath", ".git/hooks"]);
        std::fs::write(repo.join("README.md"), "base\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-q", "-m", "initial"]);

        let preview =
            waylode_lib::repository_trust::inspect(repo.to_str().unwrap()).expect("inspect trust");
        waylode_lib::repository_trust::grant(repo.to_str().unwrap(), &preview.identity, true)
            .expect("grant trust");

        let base_oid = git(&repo, &["rev-parse", "refs/heads/main"]);
        let base_tree = git(&repo, &["rev-parse", "refs/heads/main^{tree}"]);
        git(&repo, &["update-ref", "refs/heads/integration", &base_oid]);

        let (b1_name, b1_oid) = create_branch_commit(&repo, &base_oid, &base_tree, 1);
        let (b2_name, b2_oid) = create_branch_commit(&repo, &base_oid, &base_tree, 2);

        match mode {
            "shallow" => {
                std::fs::write(repo.join(".git/shallow"), format!("{base_oid}\n")).unwrap();
            }
            "replace" => {
                let b1_tree = git(&repo, &["rev-parse", &format!("{b1_oid}^{{tree}}")]);
                let repl_oid = git(
                    &repo,
                    &[
                        "commit-tree",
                        &b1_tree,
                        "-p",
                        &base_oid,
                        "-m",
                        "replaced b1",
                    ],
                );
                git(&repo, &["replace", &b1_oid, &repl_oid]);
            }
            "gpgsign" => {
                git(&repo, &["config", "commit.gpgsign", "true"]);
            }
            _ => unreachable!(),
        }

        let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig {
            window: Duration::from_millis(20),
            ..LandQueueConfig::default()
        }));
        let mut r1 = LandRequest::new(&repo, b1_name, "integration", b1_oid);
        r1.verify_in_scratch = false;
        let mut r2 = LandRequest::new(&repo, b2_name, "integration", b2_oid);
        r2.verify_in_scratch = false;
        let outcomes = registry.submit_batch(vec![r1, r2]);
        assert!(
            outcomes.iter().all(|o| o.is_ok()),
            "mode={mode} fallback failed: {outcomes:?}"
        );

        let fsck = Command::new("git")
            .current_dir(&repo)
            .args(["fsck", "--strict"])
            .output_locked()
            .expect("spawn git fsck");
        assert!(
            fsck.status.success(),
            "mode={mode} git fsck --strict failed: {}",
            String::from_utf8_lossy(&fsck.stderr)
        );
    }
}

#[test]
fn in_process_commit_matches_git_commit_tree_and_passes_fsck() {
    let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    if !manvi_gate::runs_without_manvi("in_process_commit_matches_git_commit_tree_and_passes_fsck")
    {
        return;
    }
    const AUTHOR_DATE: &str = "1700000000 +0530";
    const COMMITTER_DATE: &str = "1700000100 -0300";
    let env_serial = common::env::env_serial();
    let _env = common::env::bind_env(&env_serial)
        .remove("GIT_AUTHOR_NAME")
        .remove("GIT_AUTHOR_EMAIL")
        .remove("GIT_COMMITTER_NAME")
        .remove("GIT_COMMITTER_EMAIL")
        .set("GIT_AUTHOR_DATE", AUTHOR_DATE)
        .set("GIT_COMMITTER_DATE", COMMITTER_DATE);
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();

    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Waylode Parity"]);
    git(&repo, &["config", "user.email", "parity@waylode.dev"]);
    git(&repo, &["config", "core.hooksPath", ".git/hooks"]);
    git(&repo, &["config", "waylode.provenanceTrailers", "true"]);
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "initial"]);

    let preview =
        waylode_lib::repository_trust::inspect(repo.to_str().unwrap()).expect("inspect trust");
    waylode_lib::repository_trust::grant(repo.to_str().unwrap(), &preview.identity, true)
        .expect("grant trust");

    let base_oid = git(&repo, &["rev-parse", "refs/heads/main"]);
    let base_tree = git(&repo, &["rev-parse", "refs/heads/main^{tree}"]);
    git(&repo, &["update-ref", "refs/heads/integration", &base_oid]);

    let (b1_name, b1_oid) = create_branch_commit(&repo, &base_oid, &base_tree, 1);
    let (b2_name, b2_oid) = create_branch_commit(&repo, &base_oid, &base_tree, 2);

    let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig {
        window: Duration::from_millis(20),
        ..LandQueueConfig::default()
    }));
    let expected_tree = git(&repo, &["merge-tree", "--write-tree", &b1_oid, &b2_oid]);
    let mut r1 = LandRequest::new(&repo, b1_name, "integration", b1_oid);
    r1.verify_in_scratch = false;
    let mut r2 = LandRequest::new(&repo, b2_name, "integration", b2_oid.clone());
    r2.verify_in_scratch = false;
    r2.commit_message = Some("Custom merge message".to_string());
    let outcomes = registry.submit_batch(vec![r1, r2]);
    let landed_oid = outcomes[1]
        .as_ref()
        .expect("second branch must land as merge commit")
        .landed_oid
        .clone();

    // What `git commit-tree` writes for the values this test chose, with nothing
    // taken from the landed commit.
    let first_oid = outcomes[0]
        .as_ref()
        .expect("first branch must land")
        .landed_oid
        .clone();
    let replayed = Command::new("git")
        .current_dir(&repo)
        .args([
            "commit-tree",
            &expected_tree,
            "-p",
            &first_oid,
            "-p",
            &b2_oid,
            "-m",
            "Custom merge message",
        ])
        .env("GIT_AUTHOR_NAME", "Waylode Parity")
        .env("GIT_AUTHOR_EMAIL", "parity@waylode.dev")
        .env("GIT_AUTHOR_DATE", AUTHOR_DATE)
        .env("GIT_COMMITTER_NAME", "Waylode Parity")
        .env("GIT_COMMITTER_EMAIL", "parity@waylode.dev")
        .env("GIT_COMMITTER_DATE", COMMITTER_DATE)
        .output_locked()
        .expect("spawn git commit-tree");
    assert!(replayed.status.success());
    let expected_oid = String::from_utf8_lossy(&replayed.stdout).trim().to_string();
    assert_eq!(
        landed_oid, expected_oid,
        "in-process commit OID must match git commit-tree byte-for-byte"
    );

    let fsck = Command::new("git")
        .current_dir(&repo)
        .args(["fsck", "--strict"])
        .output_locked()
        .expect("spawn git fsck");
    assert!(
        fsck.status.success(),
        "git fsck --strict failed: {}",
        String::from_utf8_lossy(&fsck.stderr)
    );
}

#[test]
fn aborted_quarantine_batch_leaves_zero_orphan_packs() {
    let _serial = TEST_SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();

    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["config", "user.name", "Waylode Isolation"]);
    git(&repo, &["config", "user.email", "isolation@waylode.dev"]);
    git(&repo, &["config", "core.hooksPath", ".git/hooks"]);
    std::fs::write(repo.join("shared.txt"), "base\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "initial"]);

    let preview =
        waylode_lib::repository_trust::inspect(repo.to_str().unwrap()).expect("inspect trust");
    waylode_lib::repository_trust::grant(repo.to_str().unwrap(), &preview.identity, true)
        .expect("grant trust");

    let base_oid = git(&repo, &["rev-parse", "refs/heads/main"]);
    git(&repo, &["checkout", "-q", "-b", "integration"]);
    std::fs::write(repo.join("shared.txt"), "target-side change\n").unwrap();
    git(&repo, &["commit", "-q", "-am", "target conflict"]);
    git(&repo, &["checkout", "-q", "main"]);

    git(
        &repo,
        &["checkout", "-q", "-b", "agent/conflict-1", &base_oid],
    );
    std::fs::write(repo.join("shared.txt"), "agent-side change\n").unwrap();
    git(&repo, &["commit", "-q", "-am", "agent conflict"]);
    let conflict_oid = git(&repo, &["rev-parse", "HEAD"]);
    git(&repo, &["checkout", "-q", "main"]);

    let pack_dir = repo.join(".git/objects/pack");
    let packs_before: Vec<String> = std::fs::read_dir(&pack_dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();

    let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig {
        window: Duration::from_millis(20),
        ..LandQueueConfig::default()
    }));
    let mut req = LandRequest::new(&repo, "agent/conflict-1", "integration", conflict_oid);
    req.verify_in_scratch = false;
    let outcomes = registry.submit_batch(vec![req]);
    assert!(
        matches!(&outcomes[..], [Err(LandError::Conflict { paths, .. })]
            if paths.iter().any(|path| path == "shared.txt")),
        "the landing must stop at its conflict, not before it: {outcomes:?}"
    );

    let packs_after: Vec<String> = std::fs::read_dir(&pack_dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();
    assert_eq!(
        packs_before, packs_after,
        "aborted quarantine batch must leave zero orphan packs in .git/objects/pack"
    );
}

/// A test that asks for a process of its own under a name no test has must
/// fail: that process runs nothing and exits as if all were well.
#[test]
#[should_panic(expected = "no_test_has_this_name did not pass in a process of its own")]
fn a_process_of_its_own_that_runs_nothing_is_a_failure() {
    manvi_gate::runs_without_manvi("no_test_has_this_name");
}

#[test]
fn a_failure_in_a_process_of_its_own_is_told_in_its_own_words() {
    let asked = std::panic::catch_unwind(|| {
        manvi_gate::runs_without_manvi("a_failure_in_a_process_of_its_own_is_told_in_its_own_words")
    });
    match asked {
        Ok(true) => panic!("said by the body"),
        Ok(false) => panic!("a body that fails was taken for one that passed"),
        Err(told) => {
            let told = told.downcast_ref::<String>().expect("a message");
            assert!(told.contains("said by the body"), "{told}");
        }
    }
}
