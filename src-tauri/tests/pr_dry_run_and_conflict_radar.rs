//! Integration tests for quarantined cumulative PR dry-run planning and
//! PR-ref-aware, memoized conflict radar on `GitPulse` `main`.

mod common;

use std::fs;
use std::path::Path;
use tempfile::TempDir;
use waylode_lib::engine::object_quarantine::MergeCandidate;
use waylode_lib::github::orchestrate::{
    cluster_prs, plan_dry_run, PrClusterRequest, PrMergeMethod, PrPlanActionKind, PrPlanRequest,
    PR_REF_PREFIX,
};
use waylode_lib::insights::merge_conflicts::merge_conflicts;

fn snapshot_object_store(repo: &Path) -> Vec<(String, u64)> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, u64)>) {
        for entry in fs::read_dir(dir).expect("read_dir") {
            let path = entry.expect("entry").path();
            if path.is_dir() {
                walk(&path, root, out);
            } else {
                let meta = fs::metadata(&path).expect("metadata");
                let rel = path.strip_prefix(root).unwrap().display().to_string();
                out.push((rel, meta.len()));
            }
        }
    }
    let objects = repo.join(".git").join("objects");
    let mut out = Vec::new();
    walk(&objects, &objects, &mut out);
    out.sort();
    out
}

fn init_repo() -> TempDir {
    common::unmetered_spawns();
    let dir = TempDir::new().expect("tempdir");
    common::run_git(dir.path(), &["init", "-b", "main"]);
    common::run_git(
        dir.path(),
        &["config", "--local", "commit.gpgsign", "false"],
    );
    fs::write(dir.path().join("README.md"), "hello\n").unwrap();
    common::run_git(dir.path(), &["add", "README.md"]);
    common::run_git(dir.path(), &["commit", "-m", "initial"]);
    dir
}

fn rev_parse_head(repo: &Path) -> String {
    waylode_lib::engine::git_cli::git_text(repo, &["rev-parse", "HEAD"])
        .expect("rev-parse HEAD")
        .trim()
        .to_string()
}

fn create_pr_ref(
    repo: &Path,
    base: &str,
    pr_num: u64,
    file: &str,
    content: &str,
    msg: &str,
) -> String {
    common::run_git(repo, &["checkout", "--detach", base]);
    fs::write(repo.join(file), content).unwrap();
    common::run_git(repo, &["add", file]);
    common::run_git(repo, &["commit", "-m", msg]);
    let sha = rev_parse_head(repo);
    let refname = format!("{PR_REF_PREFIX}{pr_num}/head");
    common::run_git(repo, &["update-ref", &refname, &sha]);
    common::run_git(repo, &["checkout", "main"]);
    sha
}

#[test]
fn cumulative_dry_run_detects_inter_pr_conflict_and_adds_zero_odb_objects() {
    let dir = init_repo();
    let _sha1 = create_pr_ref(
        dir.path(),
        "main",
        1,
        "shared.txt",
        "from PR 1\n",
        "PR 1: shared.txt",
    );
    let _sha2 = create_pr_ref(
        dir.path(),
        "main",
        2,
        "shared.txt",
        "conflicting from PR 2\n",
        "PR 2: shared.txt",
    );

    let before = snapshot_object_store(dir.path());
    let plan = plan_dry_run(&PrPlanRequest {
        dependency_policy: Default::default(),
        auto_resolve: false,
        repo_path: dir.path().to_string_lossy().to_string(),
        base_ref: Some("main".to_string()),
        merge_method: PrMergeMethod::Squash,
        delete_branch: false,
        locked_branches: vec![],
    })
    .expect("plan_dry_run");
    let after = snapshot_object_store(dir.path());

    assert_eq!(
        before, after,
        "quarantined dry-run must add zero loose objects to .git/objects"
    );
    assert!(plan.ok);
    assert_eq!(plan.ready_to_merge, 1);
    assert_eq!(plan.skipped, 1);

    let pr1 = plan.actions.iter().find(|a| a.pr_number == 1).unwrap();
    assert_eq!(pr1.action, PrPlanActionKind::Merge);
    assert!(!pr1.has_conflicts);

    let pr2 = plan.actions.iter().find(|a| a.pr_number == 2).unwrap();
    assert_eq!(pr2.action, PrPlanActionKind::SkipConflict);
    assert!(pr2.has_conflicts);
    assert!(
        pr2.conflict_files.iter().any(|p| p == "shared.txt"),
        "expected shared.txt in conflict_files, got {:?}",
        pr2.conflict_files
    );
}

#[test]
fn clustering_and_stacked_prs_work_on_main() {
    let dir = init_repo();
    let old_main = rev_parse_head(dir.path());

    // Advance main on README.md so PR 10 conflicts.
    fs::write(dir.path().join("README.md"), "main advanced\n").unwrap();
    common::run_git(dir.path(), &["add", "README.md"]);
    common::run_git(dir.path(), &["commit", "-m", "advance main"]);

    // Conflicted parent PR 10 + dependent child PR 11.
    let sha10 = create_pr_ref(
        dir.path(),
        &old_main,
        10,
        "README.md",
        "pr10 conflict\n",
        "PR 10",
    );
    let _sha11 = create_pr_ref(
        dir.path(),
        &sha10,
        11,
        "child.txt",
        "child\n",
        "PR 11 stacked on 10",
    );

    // Clean parent PR 20 + dependent child PR 21 + duplicate PR 22 of PR 20.
    let sha20 = create_pr_ref(
        dir.path(),
        "main",
        20,
        "stack.txt",
        "line 1\n",
        "PR 20 clean parent",
    );
    let _sha21 = create_pr_ref(
        dir.path(),
        &sha20,
        21,
        "stack.txt",
        "line 1\nline 2\n",
        "PR 21 stacked on 20",
    );
    let _sha22 = create_pr_ref(
        dir.path(),
        "main",
        22,
        "stack.txt",
        "line 1\n",
        "PR 22 dup of 20",
    );

    let clusters = cluster_prs(&PrClusterRequest {
        repo_path: dir.path().to_string_lossy().to_string(),
        base_ref: Some("main".to_string()),
        locked_branches: vec![],
    })
    .expect("cluster_prs");
    assert!(clusters.ok);
    assert_eq!(clusters.duplicate_count, 1);

    let before = snapshot_object_store(dir.path());
    let plan = plan_dry_run(&PrPlanRequest {
        dependency_policy: Default::default(),
        auto_resolve: false,
        repo_path: dir.path().to_string_lossy().to_string(),
        base_ref: Some("main".to_string()),
        merge_method: PrMergeMethod::Squash,
        delete_branch: false,
        locked_branches: vec![],
    })
    .expect("plan_dry_run");
    let after = snapshot_object_store(dir.path());

    assert_eq!(before, after);
    assert!(plan.ok);

    let pr10 = plan.actions.iter().find(|a| a.pr_number == 10).unwrap();
    let pr11 = plan.actions.iter().find(|a| a.pr_number == 11).unwrap();
    let pr20 = plan.actions.iter().find(|a| a.pr_number == 20).unwrap();
    let pr21 = plan.actions.iter().find(|a| a.pr_number == 21).unwrap();
    let pr22 = plan.actions.iter().find(|a| a.pr_number == 22).unwrap();

    assert_eq!(pr10.action, PrPlanActionKind::SkipConflict);
    // Clean itself, and held back because the one it is stacked on conflicts.
    assert_eq!(pr11.action, PrPlanActionKind::SkipDependency);
    assert_eq!(pr20.action, PrPlanActionKind::Merge);
    assert_eq!(pr21.action, PrPlanActionKind::Merge);
    assert_eq!(pr22.action, PrPlanActionKind::CloseDuplicate);
}

#[test]
fn dry_run_refuses_partial_clone() {
    let dir = init_repo();
    let _sha1 = create_pr_ref(dir.path(), "main", 1, "a.txt", "a\n", "PR 1");
    common::run_git(
        dir.path(),
        &["config", "remote.origin.url", "file:///nowhere"],
    );
    common::run_git(dir.path(), &["config", "remote.origin.promisor", "true"]);

    let err = plan_dry_run(&PrPlanRequest {
        dependency_policy: Default::default(),
        auto_resolve: false,
        repo_path: dir.path().to_string_lossy().to_string(),
        base_ref: Some("main".to_string()),
        merge_method: PrMergeMethod::Squash,
        delete_branch: false,
        locked_branches: vec![],
    })
    .expect_err("partial clone must be refused");
    assert!(
        err.message().contains("partial clone"),
        "unexpected error: {}",
        err.message()
    );
}

#[test]
fn conflict_radar_discovers_pr_refs_without_mutating_odb() {
    let dir = init_repo();
    let base_oid = rev_parse_head(dir.path());

    // Advance main on README.md.
    fs::write(dir.path().join("README.md"), "main edit\n").unwrap();
    common::run_git(dir.path(), &["add", "README.md"]);
    common::run_git(dir.path(), &["commit", "-m", "main edit"]);

    // Create conflicting PR ref under `refs/waylode/pr/42/head`.
    let _pr42 = create_pr_ref(
        dir.path(),
        &base_oid,
        42,
        "README.md",
        "pr 42 edit\n",
        "PR 42 conflict",
    );

    let before = snapshot_object_store(dir.path());
    let first = merge_conflicts(dir.path().to_str().unwrap());
    let after_first = snapshot_object_store(dir.path());
    let second = merge_conflicts(dir.path().to_str().unwrap());
    let after_second = snapshot_object_store(dir.path());

    assert_eq!(before, after_first);
    assert_eq!(before, after_second);
    assert!(first.ok, "{first:?}");
    assert_eq!(first.worktrees, 2);
    assert_eq!(first.conflict, 1);
    let item = first
        .items
        .iter()
        .find(|i| i.a_path == "refs/waylode/pr/42/head" || i.b_path == "refs/waylode/pr/42/head")
        .expect("conflict involving refs/waylode/pr/42/head");
    assert_eq!(
        item.verdict,
        MergeCandidate::Conflict {
            paths: vec!["README.md".to_string()],
            paths_total: 1,
        }
    );
    assert_eq!(first, second);
}
