use std::path::Path;
use std::process::Command;

use waylode_lib::engine::turn_checkpoint::{
    capture_turn_checkpoint, list_turn_checkpoints_cursor, CaptureConfig, CaptureOutcome,
    CaptureRequest, TurnEvent,
};
use waylode_lib::engine::{GitReader, GitWriter};

fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_repo() -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().expect("tempdir");
    git(dir.path(), &["init", "-q", "-b", "main"]);
    git(dir.path(), &["config", "user.name", "Test User"]);
    git(dir.path(), &["config", "user.email", "test@example.com"]);
    let repo_str = dir.path().to_str().unwrap();
    let preview = waylode_lib::repository_trust::inspect(repo_str).expect("inspect trust");
    waylode_lib::repository_trust::grant(repo_str, &preview.identity, false)
        .expect("grant in-memory trust");
    dir
}

#[test]
fn reflog_cursor_pages_stably_under_concurrent_writes_and_searches_full_history() {
    let dir = init_repo();
    let root = dir.path();
    let repo_str = root.to_str().unwrap();

    for i in 1..=6 {
        std::fs::write(root.join("log.txt"), format!("commit {i}\n")).unwrap();
        git(root, &["add", "log.txt"]);
        let msg = if i == 2 {
            "needle-older-commit".to_string()
        } else {
            format!("regular commit {i}")
        };
        git(root, &["commit", "-q", "-m", &msg]);
    }

    let page1 = GitReader::get_reflog_cursor(repo_str, None, 2, None).expect("page 1");
    assert_eq!(page1.total, 6);
    assert_eq!(page1.filtered_total, 6);
    assert_eq!(page1.entries.len(), 2);
    assert!(page1.has_more);
    let cursor1 = page1.next_cursor.as_deref().expect("cursor 1");

    // Concurrent HEAD write arrives mid-session before page 2 is requested.
    std::fs::write(root.join("log.txt"), "concurrent 7\n").unwrap();
    git(root, &["add", "log.txt"]);
    git(root, &["commit", "-q", "-m", "concurrent commit 7"]);

    let page2 = GitReader::get_reflog_cursor(repo_str, Some(cursor1), 2, None).expect("page 2");
    assert_eq!(page2.total, 7);
    assert_eq!(page2.entries.len(), 2);
    assert!(page2.has_more);

    let p1_ids: Vec<&str> = page1.entries.iter().map(|e| e.commit_id.as_str()).collect();
    for entry in &page2.entries {
        assert!(
            !p1_ids.contains(&entry.commit_id.as_str()),
            "page 2 duplicated commit {}",
            entry.commit_id
        );
    }
    assert!(
        page2.entries[0].message.contains("regular commit 4"),
        "expected commit 4 after commits 6 and 5, got {}",
        page2.entries[0].message
    );

    // Backend query locates an older commit directly.
    let search =
        GitReader::get_reflog_cursor(repo_str, None, 2, Some("needle-older")).expect("search");
    assert_eq!(search.total, 7);
    assert_eq!(search.filtered_total, 1);
    assert_eq!(search.entries.len(), 1);
    assert!(!search.has_more);
    assert!(search.entries[0].message.contains("needle-older-commit"));
}

#[test]
fn op_snapshots_cursor_pages_stably_under_concurrent_writes_and_filters() {
    let dir = init_repo();
    let root = dir.path();
    let repo_str = root.to_str().unwrap();
    std::fs::write(root.join("a.txt"), "hello\n").unwrap();
    git(root, &["add", "a.txt"]);
    git(root, &["commit", "-q", "-m", "init"]);

    for (i, cmd) in [
        "git rebase origin/main",
        "git reset --hard needle-target",
        "git checkout -b feat/one",
        "git merge feat/two",
        "git cherry-pick abc123",
    ]
    .iter()
    .enumerate()
    {
        GitWriter::record_op_snapshot_with_limits(
            repo_str,
            cmd,
            None,
            None,
            1_700_000_000_000u64 + (i as u64) * 1000,
            100,
            86_400 * 365 * 50,
        )
        .expect("record snapshot");
    }

    let page1 = GitWriter::list_op_snapshots_cursor(repo_str, None, 2, None).expect("page 1");
    assert_eq!(page1.total, 5);
    assert_eq!(page1.filtered_total, 5);
    assert_eq!(
        page1.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![5, 4]
    );
    assert!(page1.has_more);
    assert_eq!(page1.next_cursor.as_deref(), Some("4"));

    // Concurrent op snapshot arrives mid-session.
    GitWriter::record_op_snapshot_with_limits(
        repo_str,
        "git branch -D stale",
        None,
        None,
        1_700_000_010_000,
        100,
        86_400 * 365 * 50,
    )
    .expect("concurrent snapshot");

    let page2 = GitWriter::list_op_snapshots_cursor(repo_str, Some(4), 2, None).expect("page 2");
    assert_eq!(page2.total, 6);
    assert_eq!(
        page2.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
        vec![3, 2]
    );
    assert!(page2.has_more);
    assert_eq!(page2.next_cursor.as_deref(), Some("2"));

    let filtered = GitWriter::list_op_snapshots_cursor(repo_str, None, 2, Some("needle-target"))
        .expect("filtered");
    assert_eq!(filtered.total, 6);
    assert_eq!(filtered.filtered_total, 1);
    assert_eq!(filtered.entries.len(), 1);
    assert_eq!(filtered.entries[0].seq, 2);
    assert!(!filtered.has_more);
}

#[test]
fn turn_checkpoints_cursor_pages_stably_and_preserves_predecessor_numstat() {
    let dir = init_repo();
    let root = dir.path();
    let repo_str = root.to_str().unwrap();
    std::fs::write(root.join("base.txt"), "base\n").unwrap();
    git(root, &["add", "base.txt"]);
    git(root, &["commit", "-q", "-m", "base"]);

    let turns = [
        (1_700_000_001_000u64, "turn-1-setup", "f1.txt", "line1\n"),
        (
            1_700_000_002_000u64,
            "turn-2-needle-fix",
            "f2.txt",
            "a\nb\nc\n",
        ),
        (1_700_000_003_000u64, "turn-3-refactor", "f3.txt", "x\n"),
        (1_700_000_004_000u64, "turn-4-polish", "f4.txt", "y\nz\n"),
    ];
    for (ts, label, file, content) in turns {
        std::fs::write(root.join(file), content).unwrap();
        let mut cfg = CaptureConfig::production();
        cfg.now_ms = ts;
        let res = capture_turn_checkpoint(
            repo_str,
            &CaptureRequest {
                event: TurnEvent::TurnEnd,
                session_id: Some("sess-cursor"),
                label: Some(label),
            },
            &cfg,
        );
        assert_eq!(res.outcome, CaptureOutcome::Captured, "{res:?}");
    }

    let page1 = list_turn_checkpoints_cursor(repo_str, None, 2, None).expect("page 1");
    assert_eq!(page1.total, 4);
    assert_eq!(page1.filtered_total, 4);
    assert_eq!(page1.entries.len(), 2);
    assert_eq!(page1.entries[0].label, "turn-4-polish");
    assert_eq!(page1.entries[1].label, "turn-3-refactor");
    assert!(page1.has_more);
    let cursor1 = page1.next_cursor.as_deref().expect("cursor 1");

    // Concurrent turn checkpoint arrives before page 2 is fetched.
    std::fs::write(root.join("f5.txt"), "extra\n").unwrap();
    let mut cfg5 = CaptureConfig::production();
    cfg5.now_ms = 1_700_000_005_000;
    let res5 = capture_turn_checkpoint(
        repo_str,
        &CaptureRequest {
            event: TurnEvent::TurnEnd,
            session_id: Some("sess-cursor"),
            label: Some("turn-5-concurrent"),
        },
        &cfg5,
    );
    assert_eq!(res5.outcome, CaptureOutcome::Captured, "{res5:?}");

    let page2 = list_turn_checkpoints_cursor(repo_str, Some(cursor1), 2, None).expect("page 2");
    assert_eq!(page2.total, 5);
    assert_eq!(page2.entries.len(), 2);
    assert_eq!(page2.entries[0].label, "turn-2-needle-fix");
    assert_eq!(page2.entries[1].label, "turn-1-setup");
    assert!(!page2.has_more);
    assert!(page2.next_cursor.is_none());

    // Filtered query finds turn-2 directly and preserves its numstat against
    // its true chronological predecessor (turn-1): 1 file (f2.txt), +3 lines.
    let filtered =
        list_turn_checkpoints_cursor(repo_str, None, 2, Some("needle-fix")).expect("filtered");
    assert_eq!(filtered.total, 5);
    assert_eq!(filtered.filtered_total, 1);
    assert_eq!(filtered.entries.len(), 1);
    assert_eq!(filtered.entries[0].label, "turn-2-needle-fix");
    assert_eq!(filtered.entries[0].files, 1);
    assert_eq!(filtered.entries[0].additions, 3);
    assert_eq!(filtered.entries[0].deletions, 0);
    assert!(!filtered.has_more);
}
