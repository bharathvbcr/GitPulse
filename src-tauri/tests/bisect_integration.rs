//! End-to-end integration tests for bisect detection, locked policy-gated
//! start/mark/replay/reset commands, atomic replay rollback, and live
//! `git bisect run` streaming against real Git repositories.

mod common;

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;
use waylode_lib::engine::bisect::{self, BisectVerdict};
use waylode_lib::engine::repo_op::{self, BisectLogAction, OperationKind};
use waylode_lib::procguard::LockedSpawn;

fn run_git(repo: &Path, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    cmd.current_dir(repo).args(args);
    let out = cmd.output_locked().expect("git invocation");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn init_linear_repo(count: usize) -> (TempDir, Vec<String>) {
    common::unmetered_spawns();
    let dir = TempDir::new().expect("tempdir");
    let repo = dir.path();
    run_git(repo, &["init", "-b", "main"]);
    run_git(repo, &["config", "user.email", "test@example.com"]);
    run_git(repo, &["config", "user.name", "Test User"]);
    run_git(repo, &["config", "commit.gpgsign", "false"]);
    let mut oids = Vec::with_capacity(count);
    for i in 1..=count {
        fs::write(repo.join("value.txt"), format!("{i}\n")).unwrap();
        run_git(repo, &["add", "."]);
        run_git(repo, &["commit", "-m", &format!("commit {i}")]);
        oids.push(run_git(repo, &["rev-parse", "HEAD"]));
    }
    common::trust_repo(repo);
    (dir, oids)
}

#[test]
fn bisect_start_progress_mark_undo_and_reset_end_to_end() {
    let (dir, oids) = init_linear_repo(6);
    let path = dir.path().to_str().unwrap();

    let mut judged: Vec<Vec<String>> = Vec::new();
    let (_, started) = bisect::start_with(
        path,
        Some(&oids[5]),
        std::slice::from_ref(&oids[0]),
        |argv| {
            judged.push(argv.iter().map(|s| s.to_string()).collect());
            Ok(())
        },
    )
    .expect("start bisect");

    assert_eq!(
        judged.last().unwrap(),
        &vec!["git", "bisect", "start", &oids[5], &oids[0]]
    );

    let op = started.operation.expect("active bisect operation");
    assert_eq!(op.kind, OperationKind::Bisect);
    assert_eq!(op.head_ref.as_deref(), Some("main"));
    assert!(op.current_step.is_some());
    assert!(op.total_steps.is_some());
    assert!(op.current_step.unwrap() <= op.total_steps.unwrap());
    assert!(op.incoming_ref.as_deref().unwrap().contains(".."));

    let state = op.bisect.as_ref().expect("structured bisect state");
    assert_eq!(state.bad_ref.as_deref(), Some(oids[5].as_str()));
    assert_eq!(state.good_refs, vec![oids[0].clone()]);
    assert!(!state.can_undo, "no verdict step yet to undo");
    assert!(state
        .log_entries
        .iter()
        .any(|e| e.action == BisectLogAction::Start));
    let initial_len = state.log_entries.len();

    let (_, marked) = bisect::mark_with(path, BisectVerdict::Good, None, |argv| {
        judged.push(argv.iter().map(|s| s.to_string()).collect());
        Ok(())
    })
    .expect("mark good");
    assert_eq!(judged.last().unwrap(), &vec!["git", "bisect", "good"]);
    let marked_state = marked.operation.as_ref().unwrap().bisect.as_ref().unwrap();
    assert!(marked_state.can_undo, "verdict step should now be undoable");
    assert_eq!(marked_state.log_entries.len(), initial_len + 1);

    // Undo last step via atomic BISECT_LOG replay
    let (_, replayed) = bisect::replay_with(path, None, true, |argv| {
        judged.push(argv.iter().map(|s| s.to_string()).collect());
        Ok(())
    })
    .expect("undo last bisect step");
    let after_undo_len = replayed
        .operation
        .as_ref()
        .unwrap()
        .bisect
        .as_ref()
        .unwrap()
        .log_entries
        .len();
    assert_eq!(after_undo_len, initial_len);

    // End bisect cleanly
    let (_, reset_outcome) = bisect::reset_with(path, None, |argv| {
        judged.push(argv.iter().map(|s| s.to_string()).collect());
        Ok(())
    })
    .expect("reset bisect");
    assert_eq!(judged.last().unwrap(), &vec!["git", "bisect", "reset"]);
    assert!(reset_outcome.operation.is_none());
    assert!(repo_op::detect(dir.path()).unwrap().is_none());
}

#[test]
fn failed_bisect_replay_atomically_restores_previous_state() {
    let (dir, oids) = init_linear_repo(5);
    let path = dir.path().to_str().unwrap();

    bisect::start_with(path, Some(&oids[4]), std::slice::from_ref(&oids[0]), |_| {
        Ok(())
    })
    .expect("start bisect");
    let before = repo_op::detect(dir.path()).unwrap().unwrap();
    let before_oid = before.bisect.as_ref().unwrap().current_oid.clone();

    let invalid_target = vec![
        "git bisect start".to_string(),
        "git bisect bad deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".to_string(),
    ];
    let err = bisect::replay_with(path, Some(&invalid_target), false, |_| Ok(()))
        .expect_err("replay with nonexistent commit must fail");
    assert!(
        err.message().contains("restored"),
        "expected rollback confirmation in error: {}",
        err.message()
    );

    let after = repo_op::detect(dir.path())
        .unwrap()
        .expect("previous bisect state must be restored");
    assert_eq!(after.bisect.as_ref().unwrap().current_oid, before_oid);
    assert_eq!(
        after.bisect.as_ref().unwrap().bad_ref.as_deref(),
        Some(oids[4].as_str())
    );

    bisect::reset_with(path, None, |_| Ok(())).unwrap();
}

#[cfg(unix)]
#[test]
fn automated_bisect_run_streams_output_and_identifies_first_bad_commit() {
    let (dir, oids) = init_linear_repo(6);
    let path = dir.path().to_str().unwrap();

    bisect::start_with(path, Some(&oids[5]), std::slice::from_ref(&oids[0]), |_| {
        Ok(())
    })
    .expect("start bisect");

    let mut events = Vec::new();
    let (_, outcome) = bisect::run_with(
        path,
        "test \"$(cat value.txt)\" -le 3",
        Some("run-it-1".to_string()),
        |argv| {
            assert_eq!(argv[0], "git");
            assert_eq!(argv[1], "bisect");
            assert_eq!(argv[2], "run");
            Ok(())
        },
        |ev| events.push(ev),
    )
    .expect("bisect run");

    assert_eq!(outcome.exit_code, 0);
    assert!(!events.is_empty(), "expected streamed runner log events");
    assert!(events
        .iter()
        .all(|e| e.run_id.as_deref() == Some("run-it-1")));
    let state = outcome
        .operation
        .as_ref()
        .and_then(|op| op.bisect.as_ref())
        .expect("bisect state after automated run");
    assert_eq!(state.first_bad_oid.as_deref(), Some(oids[3].as_str()));

    bisect::reset_with(path, None, |_| Ok(())).unwrap();
}
