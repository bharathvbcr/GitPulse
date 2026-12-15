//! Integration tests for 3-layer `scan_parallel_agent_radar`:
//! 1. Pre-edit file claim overlaps
//! 2. Zero-copy `WorktreeOverlay` + 1-hop CSR semantic caller/callee conflicts
//! 3. Quarantined ODB 3-way `git merge-tree` committed conflict checks

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::TempDir;
use waylode_lib::engine::agent_bus::{register_or_update_lane, scan_parallel_agent_radar};
use waylode_lib::engine::worktree::{add_worktree_with_devmap, DevmapMode, DevmapOutcome};
use waylode_lib::procguard::LockedSpawn;

fn init_repo() -> (TempDir, PathBuf) {
    common::unmetered_spawns();
    let dir = tempfile::tempdir().expect("tempdir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
    common::run_git(&repo, &["init", "-q", "-b", "main"]);
    common::run_git(&repo, &["config", "--local", "commit.gpgsign", "false"]);
    std::fs::write(
        repo.join(".git/info/exclude"),
        ".devcouncil/\n.devmap/\n.gitpulse/\n",
    )
    .expect("write exclude");
    std::fs::write(
        repo.join("Cargo.toml"),
        "[package]\nname = \"radar-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("write Cargo.toml");
    std::fs::write(
        repo.join("src/callee.rs"),
        "pub fn compute_value(x: u32) -> u32 {\n    x + 1\n}\n",
    )
    .expect("write callee.rs");
    std::fs::write(
        repo.join("src/caller.rs"),
        "use crate::callee::compute_value;\npub fn invoke_compute(x: u32) -> u32 {\n    compute_value(x) * 2\n}\n",
    )
    .expect("write caller.rs");
    std::fs::write(
        repo.join("src/lib.rs"),
        "pub mod callee;\npub mod caller;\n",
    )
    .expect("write lib.rs");
    std::fs::write(repo.join("shared.txt"), "base line\n").expect("write shared.txt");
    common::run_git(&repo, &["add", "."]);
    common::run_git(
        &repo,
        &["commit", "-q", "-m", "chore: initial radar fixture"],
    );
    (dir, repo)
}

fn add_plain_worktree(repo: &Path, name: &str, branch: &str) -> PathBuf {
    let wt = repo.parent().expect("parent").join(name);
    let wt_str = wt.to_str().expect("utf8");
    common::run_git(repo, &["worktree", "add", "-q", "-b", branch, wt_str]);
    wt
}

fn find_devmap_bin() -> Option<String> {
    if let Ok(bin) = std::env::var("GITPULSE_DEVMAP_BIN") {
        if !bin.trim().is_empty() && Path::new(&bin).is_file() {
            return Some(bin);
        }
    }
    let ok = Command::new("devmap")
        .arg("--version")
        .output_locked()
        .is_ok_and(|o| o.status.success());
    ok.then(|| "devmap".to_string())
}

fn is_ci() -> bool {
    std::env::var("CI")
        .ok()
        .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1")
}

#[test]
fn radar_layer1_detects_overlapping_file_claims() {
    let (_dir, repo) = init_repo();
    let wt_a = add_plain_worktree(&repo, "wt_a", "lane/a");
    let wt_b = add_plain_worktree(&repo, "wt_b", "lane/b");
    let repo_str = repo.to_str().expect("utf8");

    register_or_update_lane(
        repo_str,
        "agent-a",
        "lane/a",
        wt_a.to_str(),
        &[],
        &["src/callee.rs".to_string()],
        &[],
    )
    .expect("register agent-a");
    register_or_update_lane(
        repo_str,
        "agent-b",
        "lane/b",
        wt_b.to_str(),
        &[],
        &["src/callee.rs".to_string()],
        &[],
    )
    .expect("register agent-b");

    let report = scan_parallel_agent_radar(repo_str).expect("scan_parallel_agent_radar");
    assert!(
        report.lanes_registered >= 2,
        "expected >= 2 registered lanes, got {}",
        report.lanes_registered
    );
    assert!(
        report
            .claim_conflicts
            .iter()
            .any(|c| c.overlapping_files.iter().any(|p| p == "src/callee.rs")),
        "expected Layer 1 claim conflict on src/callee.rs, got: {:?}",
        report.claim_conflicts
    );
}

#[test]
fn radar_layer3_detects_committed_odb_merge_tree_conflicts() {
    let (_dir, repo) = init_repo();
    let wt_a = add_plain_worktree(&repo, "wt_odb_a", "lane/odb-a");
    let wt_b = add_plain_worktree(&repo, "wt_odb_b", "lane/odb-b");
    let repo_str = repo.to_str().expect("utf8");

    std::fs::write(wt_a.join("shared.txt"), "branch A conflicting edit\n").expect("write wt_a");
    common::run_git(&wt_a, &["add", "shared.txt"]);
    common::run_git(
        &wt_a,
        &["commit", "-q", "-m", "feat: lane A edits shared.txt"],
    );

    std::fs::write(wt_b.join("shared.txt"), "branch B conflicting edit\n").expect("write wt_b");
    common::run_git(&wt_b, &["add", "shared.txt"]);
    common::run_git(
        &wt_b,
        &["commit", "-q", "-m", "feat: lane B edits shared.txt"],
    );

    register_or_update_lane(
        repo_str,
        "odb-agent-a",
        "lane/odb-a",
        wt_a.to_str(),
        &[],
        &[],
        &[],
    )
    .expect("register odb-agent-a");
    register_or_update_lane(
        repo_str,
        "odb-agent-b",
        "lane/odb-b",
        wt_b.to_str(),
        &[],
        &[],
        &[],
    )
    .expect("register odb-agent-b");

    let report = scan_parallel_agent_radar(repo_str).expect("scan_parallel_agent_radar");
    assert!(
        report
            .odb_merge_conflicts
            .iter()
            .any(|c| c.paths.iter().any(|p| p == "shared.txt")),
        "expected Layer 3 ODB merge-tree conflict on shared.txt, got: {:?}",
        report.odb_merge_conflicts
    );
}

#[test]
fn radar_clean_disjoint_worktrees_report_no_conflicts() {
    let (_dir, repo) = init_repo();
    let wt_a = add_plain_worktree(&repo, "wt_clean_a", "lane/clean-a");
    let wt_b = add_plain_worktree(&repo, "wt_clean_b", "lane/clean-b");
    let repo_str = repo.to_str().expect("utf8");

    std::fs::write(wt_a.join("only_a.txt"), "a\n").expect("write only_a");
    common::run_git(&wt_a, &["add", "only_a.txt"]);
    common::run_git(&wt_a, &["commit", "-q", "-m", "feat: add only_a"]);

    std::fs::write(wt_b.join("only_b.txt"), "b\n").expect("write only_b");
    common::run_git(&wt_b, &["add", "only_b.txt"]);
    common::run_git(&wt_b, &["commit", "-q", "-m", "feat: add only_b"]);

    register_or_update_lane(
        repo_str,
        "clean-a",
        "lane/clean-a",
        wt_a.to_str(),
        &[],
        &["only_a.txt".to_string()],
        &[],
    )
    .expect("register clean-a");
    register_or_update_lane(
        repo_str,
        "clean-b",
        "lane/clean-b",
        wt_b.to_str(),
        &[],
        &["only_b.txt".to_string()],
        &[],
    )
    .expect("register clean-b");

    let report = scan_parallel_agent_radar(repo_str).expect("scan_parallel_agent_radar");
    assert!(report.claim_conflicts.is_empty());
    assert!(report.odb_merge_conflicts.is_empty());
    assert!(report.worktrees_scanned >= 2);
}

#[test]
fn radar_layer2_detects_csr_semantic_caller_callee_conflict_with_real_devmap_store() {
    let Some(devmap) = find_devmap_bin() else {
        assert!(
            !is_ci(),
            "CI=true requires `devmap` (or GITPULSE_DEVMAP_BIN) to test Layer 2 CSR semantic radar"
        );
        eprintln!("SKIPPED Layer 2 CSR check: devmap CLI not installed locally");
        return;
    };

    let (_dir, repo) = init_repo();
    let repo_str = repo.to_str().expect("utf8");
    let built = Command::new(&devmap)
        .args(["build", "--manifest"])
        .current_dir(&repo)
        .output_locked()
        .expect("run devmap build --manifest");
    assert!(
        built.status.success(),
        "devmap build --manifest failed: {}",
        String::from_utf8_lossy(&built.stderr)
    );

    let wt_callee = repo.parent().expect("parent").join("wt_sem_callee");
    let wt_caller = repo.parent().expect("parent").join("wt_sem_caller");
    let created_a = add_worktree_with_devmap(
        repo_str,
        wt_callee.to_str().expect("utf8"),
        Some("lane/sem-callee"),
        None,
        false,
        None,
        false,
        DevmapMode::Stacked,
    )
    .expect("add_worktree_with_devmap callee");
    assert_eq!(
        created_a.devmap,
        DevmapOutcome::Provisioned { zero_copy: true }
    );
    let created_b = add_worktree_with_devmap(
        repo_str,
        wt_caller.to_str().expect("utf8"),
        Some("lane/sem-caller"),
        None,
        false,
        None,
        false,
        DevmapMode::Stacked,
    )
    .expect("add_worktree_with_devmap caller");
    assert_eq!(
        created_b.devmap,
        DevmapOutcome::Provisioned { zero_copy: true }
    );

    // Dirty callee in wt_callee and caller in wt_caller (disjoint files, 1-hop edge).
    std::fs::write(
        wt_callee.join("src/callee.rs"),
        "pub fn compute_value(x: u32) -> u32 {\n    x + 99\n}\n",
    )
    .expect("dirty callee");
    std::fs::write(
        wt_caller.join("src/caller.rs"),
        "use crate::callee::compute_value;\npub fn invoke_compute(x: u32) -> u32 {\n    compute_value(x) * 3\n}\n",
    )
    .expect("dirty caller");

    waylode_lib::codeintel::sync_worktree_overlay(wt_callee.to_str().expect("utf8"))
        .expect("sync callee overlay");
    waylode_lib::codeintel::sync_worktree_overlay(wt_caller.to_str().expect("utf8"))
        .expect("sync caller overlay");

    let report = scan_parallel_agent_radar(repo_str).expect("scan_parallel_agent_radar");
    assert!(
        report.csr_graph_available,
        "expected CSR graph to be available after devmap build --manifest"
    );
    assert!(
        report.csr_generation.is_some(),
        "expected CSR generation to be populated"
    );
    assert!(
        !report.semantic_conflicts.is_empty(),
        "expected Layer 2 CSR semantic conflict between caller.rs and callee.rs, got empty (errors={:?})",
        report.scan_errors
    );
}
