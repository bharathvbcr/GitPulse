// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests for speculative merge-train slot chaining and in-process
//! `gix` read paths in `LandQueue`.

mod common;
#[path = "common/manvi_gate.rs"]
mod manvi_gate;

use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;
use waylode_lib::engine::land_proposals::drop_proposal;
use waylode_lib::engine::land_queue::{LandQueueConfig, LandQueueRegistry, LandRequest};
use waylode_lib::ledger::land_identity::check_already_landed;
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

#[cfg(all(unix, feature = "research-speculative-train"))]
fn make_branch_commit(repo: &Path, branch: &str, file: &str, content: &str, base: &str) -> String {
    git(repo, &["checkout", "-B", branch, base]);
    std::fs::write(repo.join(file), content).expect("write branch file");
    git(repo, &["add", file]);
    git(repo, &["commit", "-m", &format!("add {file}")]);
    let oid = git(repo, &["rev-parse", "HEAD"]);
    git(repo, &["checkout", "main"]);
    oid
}

#[cfg(all(unix, feature = "research-speculative-train"))]
#[test]
fn unverified_slot_check_failed_spawns_zero_successor_slots() {
    if !manvi_gate::runs_without_manvi("unverified_slot_check_failed_spawns_zero_successor_slots") {
        return;
    }
    // Enable the Study 009b runtime gate for this isolated integration test binary.
    let serial = common::env::env_serial();
    let _env = common::env::bind_env(&serial).set("WAYLODE_RESEARCH_SPECULATIVE_TRAIN", "1");

    let dir = tempfile::tempdir().expect("tempdir");
    let state_dir = tempfile::tempdir().expect("state_dir");
    let repo = dir.path();
    let state = state_dir.path();

    git(repo, &["init", "-b", "main"]);
    git(repo, &["config", "user.name", "Waylode Test"]);
    git(repo, &["config", "user.email", "test@waylode.dev"]);
    git(repo, &["config", "core.hooksPath", ".git/hooks"]);

    std::fs::create_dir_all(repo.join(".waylode")).unwrap();
    std::fs::write(
        repo.join(".waylode/ci.toml"),
        "[land_queue]\n\
         speculative_train_enabled = true\n\
         speculative_train_depth = 3\n\
         speculative_lookahead = false\n\
         \n\
         [[steps]]\n\
         name = \"verify\"\n\
         program = \"make\"\n\
         args = [\"verify\"]\n",
    )
    .unwrap();

    let state_str = state.to_str().expect("utf8 state dir");
    let makefile = format!(
        ".PHONY: verify\n\
         verify:\n\
         \t@if [ -f sf_1.txt ] && [ ! -f sf_2.txt ] && [ ! -f sf_3.txt ]; then \\\n\
         \t\ttouch \"{state_str}/front_entered\"; \\\n\
         \t\ti=0; while [ ! -f \"{state_str}/release_front\" ] && [ $$i -lt 100 ]; do sleep 0.05; i=$$((i+1)); done; \\\n\
         \t\texit 0; \\\n\
         \tfi\n\
         \t@if [ -f sf_2.txt ] && [ ! -f sf_3.txt ]; then \\\n\
         \t\ttouch \"{state_str}/slot1_entered\"; \\\n\
         \t\tsleep 0.25; \\\n\
         \t\texit 1; \\\n\
         \tfi\n\
         \t@if [ -f sf_3.txt ]; then \\\n\
         \t\tif [ -f sf_2.txt ] && [ ! -f \"{state_str}/release_front\" ]; then \\\n\
         \t\t\ttouch \"{state_str}/doomed_slot2_spawned\"; \\\n\
         \t\tfi; \\\n\
         \t\texit 0; \\\n\
         \tfi\n"
    );
    std::fs::write(repo.join("Makefile"), makefile).unwrap();
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "initial"]);

    let preview = waylode_lib::repository_trust::inspect(repo.to_str().unwrap()).expect("inspect");
    waylode_lib::repository_trust::grant(repo.to_str().unwrap(), &preview.identity, true)
        .expect("grant");

    let base = git(repo, &["rev-parse", "refs/heads/main"]);
    let oid1 = make_branch_commit(repo, "sf-b1", "sf_1.txt", "one\n", &base);
    let oid2 = make_branch_commit(repo, "sf-b2", "sf_2.txt", "two\n", &base);
    let oid3 = make_branch_commit(repo, "sf-b3", "sf_3.txt", "three\n", &base);

    let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig {
        window: Duration::from_millis(10),
        initial_max_size: 1,
        hard_cap: 1,
        target_latency: Duration::ZERO,
        scratch_pool_capacity: 3,
        speculative_train_enabled: true,
        speculative_train_depth: 3,
        speculative_lookahead: false,
        ..LandQueueConfig::default()
    }));

    let reg1 = Arc::clone(&registry);
    let r1 = repo.to_path_buf();
    let h1 = std::thread::spawn(move || reg1.submit(LandRequest::new(r1, "sf-b1", "main", oid1)));

    // Wait until front batch enters scratch verification.
    assert!(
        common::env::wait_until(Duration::from_secs(10), || {
            state.join("front_entered").exists()
        }),
        "front batch must enter scratch verification"
    );

    // Submit batch 2 (which will fail verification with check_failed) and batch 3.
    let reg2 = Arc::clone(&registry);
    let r2 = repo.to_path_buf();
    let h2 = std::thread::spawn(move || reg2.submit(LandRequest::new(r2, "sf-b2", "main", oid2)));

    assert!(
        common::env::wait_until(Duration::from_secs(10), || {
            state.join("slot1_entered").exists()
        }),
        "slot 1 must enter scratch verification for batch 2"
    );

    let reg3 = Arc::clone(&registry);
    let r3 = repo.to_path_buf();
    let h3 = std::thread::spawn(move || reg3.submit(LandRequest::new(r3, "sf-b3", "main", oid3)));

    // Give slot 1 time to fail verification (0.25s) plus extra margin for any
    // premature successor slot to start if the bug is present.
    std::thread::sleep(Duration::from_millis(600));

    let doomed_spawned = state.join("doomed_slot2_spawned").exists();
    std::fs::write(state.join("release_front"), "go\n").unwrap();

    let out1 = h1.join().expect("join h1");
    let out2 = h2.join().expect("join h2");
    let out3 = h3.join().expect("join h3");

    assert!(out1.is_ok(), "batch 1 must land: {out1:?}");
    assert!(out2.is_err(), "batch 2 must fail verification: {out2:?}");
    assert!(out3.is_ok(), "batch 3 must land cleanly: {out3:?}");
    assert!(
        !doomed_spawned,
        "slot 1 failing with check_failed must spawn zero successor slots (slot 2 chained onto unverified slot 1!)"
    );
}

#[test]
fn clean_batch_landing_and_in_process_reads_succeed() {
    if !manvi_gate::runs_without_manvi("clean_batch_landing_and_in_process_reads_succeed") {
        return;
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path();
    git(repo, &["init", "-b", "dev"]);
    git(repo, &["config", "user.name", "Waylode Test"]);
    git(repo, &["config", "user.email", "test@waylode.dev"]);
    git(repo, &["config", "core.hooksPath", ".git/hooks"]);
    std::fs::write(repo.join("README.md"), "base\n").unwrap();
    git(repo, &["add", "."]);
    git(repo, &["commit", "-m", "initial"]);

    let preview = waylode_lib::repository_trust::inspect(repo.to_str().unwrap()).expect("inspect");
    waylode_lib::repository_trust::grant(repo.to_str().unwrap(), &preview.identity, true)
        .expect("grant");

    let base = git(repo, &["rev-parse", "refs/heads/dev"]);
    let mut branches = Vec::new();
    for i in 0..5 {
        let b = format!("clean-{i}");
        git(repo, &["checkout", "-B", &b, &base]);
        std::fs::write(repo.join(format!("clean_{i}.txt")), "ok\n").expect("write");
        git(repo, &["add", &format!("clean_{i}.txt")]);
        git(repo, &["commit", "-m", &format!("add clean_{i}.txt")]);
        let oid = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["checkout", "dev"]);
        branches.push((b, oid));
    }

    let registry = Arc::new(LandQueueRegistry::new(LandQueueConfig {
        window: Duration::from_millis(10),
        initial_max_size: 5,
        hard_cap: 5,
        ..LandQueueConfig::default()
    }));

    let requests: Vec<LandRequest> = branches
        .iter()
        .map(|(b, oid)| {
            let mut req = LandRequest::new(repo, b, "dev", oid);
            req.verify_in_scratch = false;
            req
        })
        .collect();
    let outcomes = registry.submit_batch(requests);
    for o in &outcomes {
        assert!(o.is_ok(), "clean branch must land: {o:?}");
    }

    let tip = git(repo, &["rev-parse", "refs/heads/dev"]);
    let already = check_already_landed(repo, "refs/heads/dev", &branches[0].1, &tip)
        .expect("check_already_landed");
    assert!(
        already.is_some(),
        "landed branch must be detected by check_already_landed"
    );
    assert!(already.unwrap().reverted_by.is_none());

    let dropped = drop_proposal(repo, "dev", &branches[0].1).expect("drop_proposal");
    assert!(!dropped, "branch without proposal must return Ok(false)");
}
