// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration parity tests comparing `work_snapshot::build_work_snapshot`
//! against the individual local commands on a real multi-worktree repository.

mod common;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use waylode_lib::engine::git_cli::{git_text, validate_repo};
use waylode_lib::engine::repo_op::{self, OperationKind};
use waylode_lib::engine::worktree::{list_worktrees_scanned, ScanDepth};
use waylode_lib::engine::RepoOperation;
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::work_snapshot::{build_work_snapshot, LEDGER_WINDOW};

fn git_in(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {args:?} failed in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
}

fn make_multi_worktree_fixture(linked_count: usize) -> (tempfile::TempDir, PathBuf, Vec<PathBuf>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let main_path = dir.path().join("main");
    std::fs::create_dir_all(&main_path).expect("create main");

    git_in(&main_path, &["init", "-b", "main"]);
    git_in(&main_path, &["config", "user.name", "Test User"]);
    git_in(&main_path, &["config", "user.email", "test@example.com"]);
    std::fs::write(main_path.join("README.md"), "# fixture\n").expect("write README");
    git_in(&main_path, &["add", "README.md"]);
    git_in(&main_path, &["commit", "-m", "initial commit"]);

    let main_canon = main_path.canonicalize().expect("canonicalize main");
    let main_str = main_canon.to_str().expect("utf8 main path");
    let preview = waylode_lib::repository_trust::inspect(main_str).expect("inspect fixture");
    waylode_lib::repository_trust::grant(main_str, &preview.identity, cfg!(unix))
        .expect("grant trust");

    let mut worktrees = vec![main_canon.clone()];
    for i in 0..linked_count {
        let wt = dir.path().join(format!("wt-{i:02}"));
        let branch = format!("feat/wt-{i:02}");
        git_in(
            &main_canon,
            &[
                "worktree",
                "add",
                "-b",
                &branch,
                wt.to_str().expect("utf8 path"),
            ],
        );
        let wt_canon = wt.canonicalize().expect("canonicalize wt");
        std::fs::write(wt_canon.join("dirty.txt"), format!("dirty-{i}\n"))
            .expect("write dirty file");
        worktrees.push(wt_canon);
    }

    (dir, main_canon, worktrees)
}

/// The entry for `worktree`. A worktree is listed as Git names it, which on Windows is
/// not how `canonicalize` spells the same directory.
fn listed<'a, T>(by_path: &'a HashMap<String, T>, worktree: &str) -> Option<&'a T> {
    let worktree = waylode_lib::engine::process::canonicalize_plain(Path::new(worktree)).ok()?;
    by_path
        .iter()
        .find(|(path, _)| Path::new(path) == worktree)
        .map(|(_, value)| value)
}

#[test]
fn work_snapshot_parity_with_individual_commands() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let (_dir, main_path, worktrees) = make_multi_worktree_fixture(3);
    let repo_str = main_path.to_string_lossy().into_owned();

    // Bind two worktrees to tasks so the ledger and bindings facets are populated.
    let wt1 = worktrees[1].to_string_lossy().into_owned();
    let wt2 = worktrees[2].to_string_lossy().into_owned();
    waylode_lib::ledger::bindings::bind(&repo_str, &wt1, "TASK-ALPHA").expect("bind wt1");
    waylode_lib::ledger::bindings::bind(&repo_str, &wt2, "TASK-BETA").expect("bind wt2");

    // Park a merge marker in wt3 to verify parked-operation detection parity.
    let wt3 = &worktrees[3];
    let wt3_git_dir_raw = git_text(wt3, &["rev-parse", "--git-dir"]).expect("rev-parse --git-dir");
    let wt3_git_dir = {
        let p = PathBuf::from(wt3_git_dir_raw.trim());
        if p.is_absolute() {
            p
        } else {
            wt3.join(p)
        }
    };
    let head_oid = git_text(wt3, &["rev-parse", "HEAD"])
        .expect("rev-parse HEAD")
        .trim()
        .to_string();
    std::fs::write(wt3_git_dir.join("MERGE_HEAD"), format!("{head_oid}\n"))
        .expect("write MERGE_HEAD");

    // Create a valid grants file so grants facet is present and readable.
    let grants_file = waylode_lib::grants::grants_path(&repo_str);
    if let Some(parent) = grants_file.parent() {
        std::fs::create_dir_all(parent).expect("create grants parent");
    }
    std::fs::write(&grants_file, r#"{"grants":[]}"#).expect("write grants");

    // Run the composite snapshot.
    let snap = build_work_snapshot(&repo_str, LEDGER_WINDOW);

    // Run each individual command path and compare.
    let validated = validate_repo(&repo_str).expect("validate_repo");
    let address = waylode_lib::ledger::bindings::repository_address(&validated.to_string_lossy())
        .expect("repository_address");
    let ind_tasks = waylode_lib::tasks::view(&address.anchor);
    let ind_worktrees =
        list_worktrees_scanned(&repo_str, ScanDepth::Dirty).expect("list_worktrees");
    let ind_ledger =
        waylode_lib::ledger::tail(&address.anchor, 0, LEDGER_WINDOW).expect("ledger::tail");
    let ind_grants = waylode_lib::grants::view(&repo_str);
    // The snapshot bounds its operation probes and binding lookups by the
    // configured fleet limit (#2299), so the independent reads use the same one.
    let snapshot_worktrees = waylode_lib::tool_config::fleet_limits().max_snapshot_worktrees;

    let mut ind_operations: HashMap<String, Option<RepoOperation>> = HashMap::new();
    for wt in ind_worktrees
        .iter()
        .filter(|w| !w.is_bare)
        .take(snapshot_worktrees)
    {
        let wt_repo = validate_repo(&wt.path).expect("validate wt");
        let op = repo_op::detect(&wt_repo).expect("repo_op::detect");
        ind_operations.insert(wt.path.clone(), op);
    }

    let mut ind_bindings: HashMap<String, String> = HashMap::new();
    for wt in ind_worktrees.iter().take(snapshot_worktrees) {
        if let Some(task_id) =
            waylode_lib::ledger::bindings::resolve(&repo_str, &wt.path).expect("resolve binding")
        {
            ind_bindings.insert(wt.path.clone(), task_id);
        }
    }

    let mut ind_task_ids: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    if ind_tasks.available && ind_tasks.error.is_empty() {
        for lease in &ind_tasks.leases {
            if seen.insert(lease.task_id.clone()) {
                ind_task_ids.push(lease.task_id.clone());
            }
        }
    }
    for wt in ind_worktrees.iter().take(snapshot_worktrees) {
        if let Some(task_id) = ind_bindings.get(&wt.path) {
            if seen.insert(task_id.clone()) {
                ind_task_ids.push(task_id.clone());
            }
        }
    }
    let ind_scopes =
        waylode_lib::tasks::scopes(&address.anchor, &ind_task_ids).expect("tasks::scopes");

    assert!(snap.tasks.ok);
    assert_eq!(
        serde_json::to_value(snap.tasks.value.as_ref().unwrap()).unwrap(),
        serde_json::to_value(&ind_tasks).unwrap()
    );

    assert!(snap.worktrees.ok);
    assert_eq!(
        serde_json::to_value(snap.worktrees.value.as_ref().unwrap()).unwrap(),
        serde_json::to_value(&ind_worktrees).unwrap()
    );

    assert!(snap.ledger.ok);
    assert_eq!(
        serde_json::to_value(snap.ledger.value.as_ref().unwrap()).unwrap(),
        serde_json::to_value(&ind_ledger).unwrap()
    );

    assert!(snap.grants.ok);
    assert_eq!(
        serde_json::to_value(snap.grants.value.as_ref().unwrap()).unwrap(),
        serde_json::to_value(&ind_grants).unwrap()
    );

    assert!(snap.operations.ok);
    let snap_ops = snap.operations.value.as_ref().unwrap();
    assert_eq!(
        serde_json::to_value(&snap_ops.by_path).unwrap(),
        serde_json::to_value(&ind_operations).unwrap()
    );
    assert_eq!(snap_ops.failed, 0);
    assert!(!snap_ops.truncated);
    assert_eq!(
        listed(&snap_ops.by_path, &wt3.to_string_lossy())
            .and_then(|o| o.as_ref())
            .map(|o| o.kind),
        Some(OperationKind::Merge)
    );

    assert!(snap.bindings.ok);
    let snap_binds = snap.bindings.value.as_ref().unwrap();
    assert_eq!(snap_binds.by_path, ind_bindings);
    assert_eq!(
        listed(&snap_binds.by_path, &wt1).map(String::as_str),
        Some("TASK-ALPHA")
    );
    assert_eq!(
        listed(&snap_binds.by_path, &wt2).map(String::as_str),
        Some("TASK-BETA")
    );
    assert_eq!(snap_binds.failed, 0);
    assert!(!snap_binds.truncated);

    assert!(snap.scopes.ok);
    assert_eq!(snap.scopes.value.as_ref().unwrap().items, ind_scopes);
    assert!(!snap.truncation.operations_truncated);
    assert!(!snap.truncation.bindings_truncated);
    assert!(!snap.truncation.titles_truncated);
    assert_eq!(snap.truncation.ledger_limit, LEDGER_WINDOW);
}

#[test]
fn work_snapshot_reports_per_facet_errors_without_hiding_healthy_facets() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let dir = tempfile::tempdir().expect("tempdir");
    let missing_repo = dir.path().join("not-a-git-repo");
    std::fs::create_dir_all(&missing_repo).expect("create dir");
    let grants_file = waylode_lib::grants::grants_path(&missing_repo.to_string_lossy());
    std::fs::create_dir_all(grants_file.parent().unwrap()).expect("create grants dir");
    std::fs::write(&grants_file, r#"{"grants":[]}"#).expect("write grants");

    let snap = build_work_snapshot(&missing_repo.to_string_lossy(), LEDGER_WINDOW);
    assert!(!snap.tasks.ok);
    assert!(snap.tasks.error.is_some());
    assert!(!snap.worktrees.ok);
    assert!(snap.worktrees.error.is_some());
    assert!(!snap.ledger.ok);
    assert!(snap.ledger.error.is_some());
    assert!(snap.grants.ok);
    assert!(snap.grants.value.as_ref().unwrap().available);
}
