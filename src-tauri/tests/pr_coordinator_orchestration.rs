// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;
use waylode_lib::github::orchestrate::{plan_dry_run, PrPlanRequest, PR_REF_PREFIX};
use waylode_lib::github::pr_coordinator::PrCoordinator;
use waylode_lib::github::pr_order::{PrSnapshotEntry, PrSnapshotOptions};
use waylode_lib::procguard::LockedSpawn;

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Waylode Test")
        .env("GIT_AUTHOR_EMAIL", "test@waylode.local")
        .env("GIT_COMMITTER_NAME", "Waylode Test")
        .env("GIT_COMMITTER_EMAIL", "test@waylode.local")
        .output_locked()
        .expect("git command should spawn");
    assert!(
        out.status.success(),
        "git {:?} failed:\nstdout: {}\nstderr: {}",
        args,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_repo() -> TempDir {
    let dir = TempDir::new().expect("tempdir");
    git(dir.path(), &["init", "-b", "main"]);
    common::trust_repo(dir.path());
    fs::create_dir_all(dir.path().join("src")).unwrap();
    fs::write(
        dir.path().join("src/core.rs"),
        "pub fn core() -> i32 { 1 }\n",
    )
    .unwrap();
    fs::write(dir.path().join("src/app.rs"), "pub fn app() -> i32 { 2 }\n").unwrap();
    fs::write(dir.path().join("src/ui.rs"), "pub fn ui() -> i32 { 3 }\n").unwrap();
    git(dir.path(), &["add", "."]);
    git(dir.path(), &["commit", "-m", "initial commit"]);
    dir
}

fn commit_pr_ref(
    repo: &Path,
    pr_number: u64,
    parent_ref: &str,
    rel_path: &str,
    content: &str,
    msg: &str,
) -> String {
    git(
        repo,
        &["checkout", "-B", &format!("tmp-pr-{pr_number}"), parent_ref],
    );
    let full = repo.join(rel_path);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(&full, content).unwrap();
    git(repo, &["add", rel_path]);
    git(repo, &["commit", "-m", msg]);
    let sha = git(repo, &["rev-parse", "HEAD"]);
    git(
        repo,
        &["update-ref", &format!("{PR_REF_PREFIX}{pr_number}"), &sha],
    );
    git(repo, &["checkout", "main"]);
    git(repo, &["branch", "-D", &format!("tmp-pr-{pr_number}")]);
    sha
}

fn write_devmap_edge(repo: &Path, from_file: &str, to_file: &str) {
    let path = waylode_lib::devmap::viz::code_graph_path(repo);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    let graph = serde_json::json!({
        "nodes": [
            { "id": "n1", "path": from_file },
            { "id": "n2", "path": to_file }
        ],
        "edges": [
            { "source": "n1", "target": "n2", "kind": "imports" }
        ]
    });
    fs::write(path, serde_json::to_string_pretty(&graph).unwrap()).unwrap();
}

fn collect_git_objects(repo: &Path) -> BTreeSet<String> {
    let objects_dir = repo.join(".git/objects");
    let mut set = BTreeSet::new();
    if let Ok(entries) = fs::read_dir(&objects_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if entry.path().is_dir() {
                if let Ok(sub) = fs::read_dir(entry.path()) {
                    for s in sub.flatten() {
                        set.insert(format!("{name}/{}", s.file_name().to_string_lossy()));
                    }
                }
            }
        }
    }
    set
}

#[test]
fn offline_local_ref_snapshot_shares_cache_with_live_entries_and_invalidates_on_devmap_change() {
    common::unmetered_spawns();
    let dir = init_repo();
    let repo = dir.path();
    let base_sha = git(repo, &["rev-parse", "HEAD"]);

    let sha1 = commit_pr_ref(
        repo,
        1,
        "main",
        "src/core.rs",
        "pub fn core() -> i32 { 10 }\n",
        "update core",
    );
    let sha2 = commit_pr_ref(
        repo,
        2,
        "main",
        "src/app.rs",
        "pub fn app() -> i32 { 20 }\n",
        "update app",
    );
    write_devmap_edge(repo, "src/app.rs", "src/core.rs");

    let repo_str = repo.to_string_lossy().to_string();
    let coordinator = PrCoordinator::for_repo(&repo_str);
    let report = coordinator
        .order_snapshot_from_local_refs(&repo_str, Some("HEAD"), None, PrSnapshotOptions::default())
        .expect("offline local ref snapshot should succeed");

    assert!(report.devmap_available);
    assert!(!report.from_cache);
    assert_eq!(report.order.len(), 2);
    assert_eq!(report.order[0].number, 1);
    assert_eq!(report.order[1].number, 2);
    assert!(report
        .dependencies
        .iter()
        .any(|d| d.upstream_pr == 1 && d.downstream_pr == 2));

    // Calling with live entries that resolve to the same base_sha and head_shas
    // must hit the exact same PrCoordinator cache entry.
    let live_entries = vec![
        PrSnapshotEntry {
            number: 1,
            title: "PR #1".to_string(),
            head_ref: format!("{PR_REF_PREFIX}1"),
            head_oid: sha1,
            base_ref: "main".to_string(),
            base_oid: Some(base_sha.clone()),
            url: String::new(),
            is_draft: false,
        },
        PrSnapshotEntry {
            number: 2,
            title: "PR #2".to_string(),
            head_ref: format!("{PR_REF_PREFIX}2"),
            head_oid: sha2,
            base_ref: "main".to_string(),
            base_oid: Some(base_sha),
            url: String::new(),
            is_draft: false,
        },
    ];
    let cached =
        coordinator.order_snapshot_from_entries(repo, live_entries, PrSnapshotOptions::default());
    assert!(cached.from_cache, "expected shared cache hit");
    assert_eq!(cached.order[0].number, 1);
    assert_eq!(cached.order[1].number, 2);

    // Flip the DevMap edge -> fingerprint changes -> cache invalidates immediately.
    write_devmap_edge(repo, "src/core.rs", "src/app.rs");
    let refreshed = coordinator
        .order_snapshot_from_local_refs(&repo_str, Some("HEAD"), None, PrSnapshotOptions::default())
        .expect("refreshed snapshot should succeed");
    assert!(!refreshed.from_cache, "DevMap change must invalidate cache");
    assert_eq!(refreshed.order[0].number, 2);
    assert_eq!(refreshed.order[1].number, 1);
}

#[test]
fn snapshot_respects_configurable_max_prs_and_warns_on_truncation() {
    common::unmetered_spawns();
    let dir = init_repo();
    let repo = dir.path();

    for n in 1..=4 {
        commit_pr_ref(
            repo,
            n,
            "main",
            &format!("src/file_{n}.rs"),
            &format!("pub fn f{n}() -> i32 {{ {n} }}\n"),
            &format!("add file {n}"),
        );
    }

    let repo_str = repo.to_string_lossy().to_string();
    let coordinator = PrCoordinator::for_repo(&repo_str);
    let opts = PrSnapshotOptions {
        max_prs: 2,
        ..PrSnapshotOptions::default()
    };
    let report = coordinator
        .order_snapshot_from_local_refs(&repo_str, Some("HEAD"), None, opts)
        .expect("truncated snapshot should succeed");

    assert_eq!(report.prs_total, 4);
    assert!(report.truncated);
    assert_eq!(report.order.len(), 2);
    assert!(
        report.warnings.iter().any(|w| w.contains("2")),
        "expected truncation warning naming active cap 2, got: {:?}",
        report.warnings
    );
}

#[test]
fn plan_dry_run_unifies_devmap_and_stacked_order_surfaces_metadata_and_quarantines_objects() {
    common::unmetered_spawns();
    let dir = init_repo();
    let repo = dir.path();

    commit_pr_ref(
        repo,
        10,
        "main",
        "src/core.rs",
        "pub fn core() -> i32 { 100 }\n",
        "pr 10 core",
    );
    commit_pr_ref(
        repo,
        20,
        "main",
        "src/app.rs",
        "pub fn app() -> i32 { 200 }\n",
        "pr 20 app",
    );
    // PR 30 is stacked on PR 20.
    commit_pr_ref(
        repo,
        30,
        &format!("{PR_REF_PREFIX}20"),
        "src/ui.rs",
        "pub fn ui() -> i32 { 300 }\n",
        "pr 30 ui stacked on 20",
    );
    // PR 40 conflicts with PR 10 on src/core.rs.
    commit_pr_ref(
        repo,
        40,
        "main",
        "src/core.rs",
        "pub fn core() -> i32 { 400 }\n",
        "pr 40 conflicting core",
    );

    // DevMap says src/app.rs depends on src/core.rs => PR 20 depends on PR 10.
    write_devmap_edge(repo, "src/app.rs", "src/core.rs");

    let objects_before = collect_git_objects(repo);
    let refs_before = git(repo, &["show-ref"]);

    let req = PrPlanRequest {
        repo_path: repo.to_string_lossy().to_string(),
        base_ref: Some("HEAD".to_string()),
        ..Default::default()
    };

    let plan1 = plan_dry_run(&req).expect("plan_dry_run should succeed");
    let objects_after = collect_git_objects(repo);
    let refs_after = git(repo, &["show-ref"]);

    assert_eq!(
        objects_before, objects_after,
        "plan_dry_run must not write to .git/objects"
    );
    assert_eq!(
        refs_before, refs_after,
        "plan_dry_run must not modify .git/refs"
    );

    assert!(plan1.devmap_available);
    assert!(!plan1.truncated);
    assert!(!plan1.order_from_cache);

    let pos = |pr: u64| {
        plan1
            .actions
            .iter()
            .position(|a| a.pr_number == pr)
            .unwrap_or_else(|| panic!("PR #{pr} missing from actions"))
    };
    assert!(pos(10) < pos(20), "DevMap must order #10 before #20");
    assert!(pos(20) < pos(30), "stacked_on must order #20 before #30");

    let act20 = plan1.actions.iter().find(|a| a.pr_number == 20).unwrap();
    assert!(act20.depends_on.contains(&10));

    let act30 = plan1.actions.iter().find(|a| a.pr_number == 30).unwrap();
    assert!(act30.depends_on.contains(&20));

    assert!(plan1
        .dependencies
        .iter()
        .any(|d| d.upstream_pr == 10 && d.downstream_pr == 20));
    assert!(plan1
        .dependencies
        .iter()
        .any(|d| d.upstream_pr == 20 && d.downstream_pr == 30 && d.basis == "stacked_branch"));
    assert!(plan1
        .conflicts
        .iter()
        .any(|c| (c.pr_a == 10 && c.pr_b == 40) || (c.pr_a == 40 && c.pr_b == 10)));

    let act40 = plan1.actions.iter().find(|a| a.pr_number == 40).unwrap();
    assert!(act40.conflicts_with.contains(&10));

    // Re-running must produce identical plan_hash and hit PrCoordinator cache.
    let plan2 = plan_dry_run(&req).expect("second plan_dry_run should succeed");
    assert_eq!(plan1.plan_hash, plan2.plan_hash);
    assert!(plan2.order_from_cache);
}
