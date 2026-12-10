//! Turn checkpoints against real repositories.

use super::*;
use crate::procguard::LockedSpawn;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) -> std::process::Output {
    let mut command = Command::new("git");
    crate::test_support::pin_git(&mut command);
    command
        .args(args)
        .current_dir(dir)
        .output_locked()
        .unwrap_or_else(|e| panic!("spawn git {}: {e}", args.join(" ")))
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let out = git(dir, args);
    assert!(
        out.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

fn init() -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    git_ok(dir.path(), &["init", "-q", "-b", "main"]);
    for (k, v) in [
        ("user.name", "t"),
        ("user.email", "t@t"),
        ("commit.gpgsign", "false"),
        ("core.autocrlf", "false"),
    ] {
        git_ok(dir.path(), &["config", k, v]);
    }
    std::fs::write(dir.path().join("tracked.txt"), "base\n").unwrap();
    git_ok(dir.path(), &["add", "tracked.txt"]);
    git_ok(dir.path(), &["commit", "-q", "-m", "init"]);
    crate::test_support::trust_repo(dir.path());
    dir
}

fn path_of(dir: &tempfile::TempDir) -> String {
    dir.path().to_str().unwrap().to_string()
}

fn secret() -> String {
    format!("{}{}", "ghp_", "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8")
}

struct Rig {
    index_dir: tempfile::TempDir,
    cfg: CaptureConfig,
}

fn rig(now_ms: u64) -> Rig {
    let index_dir = tempfile::TempDir::new().unwrap();
    let cfg = CaptureConfig {
        now_ms,
        index_dir: Some(index_dir.path().to_path_buf()),
        ..CaptureConfig::production()
    };
    Rig { index_dir, cfg }
}

fn take(dir: &tempfile::TempDir, cfg: &CaptureConfig) -> CaptureResult {
    take_as(
        dir,
        cfg,
        TurnEvent::TurnStart,
        Some("sess-1"),
        Some("label"),
    )
}

fn take_as(
    dir: &tempfile::TempDir,
    cfg: &CaptureConfig,
    event: TurnEvent,
    session: Option<&str>,
    label: Option<&str>,
) -> CaptureResult {
    capture_turn_checkpoint(
        &path_of(dir),
        &CaptureRequest {
            event,
            session_id: session,
            label,
        },
        cfg,
    )
}

fn tree_names(dir: &Path, commit: &str) -> Vec<String> {
    let out = git(dir, &["ls-tree", "-r", "-z", "--name-only", commit]);
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn refs_under(dir: &Path, prefix: &str) -> Vec<String> {
    git_ok(dir, &["for-each-ref", "--format=%(refname)", prefix])
        .lines()
        .map(str::to_string)
        .collect()
}

fn dir_is_empty(dir: &Path) -> bool {
    std::fs::read_dir(dir).unwrap().next().is_none()
}

// ── the repository is left exactly as found ──────────────────────────────────

#[test]
fn capture_leaves_index_head_status_and_stash_exactly_as_found() {
    let dir = init();
    let root = dir.path();
    std::fs::write(root.join("seed.txt"), "s\n").unwrap();
    git_ok(root, &["add", "seed.txt"]);
    git_ok(root, &["commit", "-q", "-m", "two"]);
    std::fs::write(root.join("seed.txt"), "stashed\n").unwrap();
    git_ok(root, &["stash", "push", "-q", "-m", "mine"]);
    std::fs::write(root.join("tracked.txt"), "edited\n").unwrap();
    std::fs::write(root.join("staged.txt"), "staged\n").unwrap();
    git_ok(root, &["add", "staged.txt"]);
    std::fs::write(root.join("fresh.txt"), "fresh\n").unwrap();

    // `status` refreshes the index's stat data; settle it before the baseline.
    let status = |r: &Path| git_ok(r, &["status", "--porcelain=v2", "--untracked-files=all"]);
    let before_status = status(root);
    let index_before = std::fs::read(root.join(".git/index")).unwrap();
    let head_before = git_ok(root, &["rev-parse", "HEAD"]);
    let stash_before = git_ok(root, &["stash", "list"]);
    let refs_before = git_ok(root, &["for-each-ref", "--format=%(refname)"]);

    let rig = rig(1_000_000);
    let result = take(&dir, &rig.cfg);
    assert_eq!(result.outcome, CaptureOutcome::Captured, "{result:?}");

    assert_eq!(
        std::fs::read(root.join(".git/index")).unwrap(),
        index_before
    );
    assert_eq!(git_ok(root, &["rev-parse", "HEAD"]), head_before);
    assert_eq!(status(root), before_status);
    assert_eq!(git_ok(root, &["stash", "list"]), stash_before);
    let refs_after = git_ok(root, &["for-each-ref", "--format=%(refname)"]);
    let added: Vec<&str> = refs_after
        .lines()
        .filter(|r| !refs_before.lines().any(|b| b == *r))
        .collect();
    assert_eq!(added.len(), 1, "{added:?}");
    assert!(added[0].starts_with(TURN_REF_PREFIX));
    assert_eq!(
        std::fs::read_to_string(root.join("tracked.txt")).unwrap(),
        "edited\n"
    );
    assert!(dir_is_empty(rig.index_dir.path()));

    let commit = result.commit.unwrap();
    let names = tree_names(root, &commit);
    assert!(names.contains(&"fresh.txt".to_string()), "{names:?}");
    assert!(names.contains(&"staged.txt".to_string()));
    assert_eq!(
        git_ok(root, &["show", &format!("{commit}:tracked.txt")]),
        "edited"
    );
    assert_eq!(
        git_ok(root, &["rev-parse", &format!("{commit}^")]),
        head_before
    );
}

// ── secrets ──────────────────────────────────────────────────────────────────

#[test]
fn untracked_files_enter_unless_ignored_env_or_flagged_and_the_omissions_are_counted() {
    let dir = init();
    let root = dir.path();
    assert!(
        dc_redact::contains_secret(&secret()),
        "the fixture must be a shape"
    );
    std::fs::write(root.join(".gitignore"), "ignored.log\n").unwrap();
    std::fs::write(root.join("ignored.log"), "x\n").unwrap();
    std::fs::write(root.join("new.txt"), "n\n").unwrap();
    std::fs::create_dir(root.join("sub dir")).unwrap();
    std::fs::write(root.join("sub dir/na\u{ef}ve fil\u{e9}.txt"), "u\n").unwrap();
    std::fs::write(root.join(".env"), "A=1\n").unwrap();
    std::fs::write(root.join(".env.local"), "A=2\n").unwrap();
    std::fs::write(root.join("leak.txt"), format!("token = {}\n", secret())).unwrap();

    let rig = rig(1_000_000);
    let result = take(&dir, &rig.cfg);
    assert_eq!(result.outcome, CaptureOutcome::Captured, "{result:?}");
    let commit = result.commit.clone().unwrap();
    let names = tree_names(root, &commit);
    for kept in [
        "new.txt",
        "sub dir/na\u{ef}ve fil\u{e9}.txt",
        ".gitignore",
        "tracked.txt",
    ] {
        assert!(names.contains(&kept.to_string()), "{kept} in {names:?}");
    }
    for left_out in ["ignored.log", ".env", ".env.local", "leak.txt"] {
        assert!(
            !names.contains(&left_out.to_string()),
            "{left_out} in {names:?}"
        );
    }
    let om = &result.omissions;
    assert_eq!(om.untracked_found, 6);
    assert_eq!(om.untracked_admitted, 3);
    assert_eq!(om.env_files, 2);
    assert_eq!(om.secret_flagged, 1);
    assert!(om.is_partial());
    assert_eq!(om.untracked_omitted(), 3);

    // The same facts are in the commit message and survive a list.
    let message = git_ok(root, &["log", "-1", "--format=%B", &commit]);
    assert!(
        message.contains("GitPulse-Untracked: found=6 admitted=3 env=2 flagged=1"),
        "{message}"
    );
    let listed = list_turn_checkpoints(&path_of(&dir), 5).unwrap();
    assert_eq!(listed.entries[0].omissions.secret_flagged, 1);
    assert_eq!(listed.entries[0].omissions.env_files, 2);
}

#[test]
fn a_scanner_that_fails_admits_no_untracked_file_but_still_captures_tracked_changes() {
    let dir = init();
    let root = dir.path();
    std::fs::write(root.join("tracked.txt"), "edited\n").unwrap();
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    std::fs::write(root.join("b.txt"), "b\n").unwrap();
    let mut rig = rig(1_000_000);
    rig.cfg.scanner = |_| Err("scanner unavailable".into());
    let result = take(&dir, &rig.cfg);
    assert_eq!(result.outcome, CaptureOutcome::Captured, "{result:?}");
    let names = tree_names(root, &result.commit.clone().unwrap());
    assert_eq!(names, vec!["tracked.txt".to_string()]);
    assert_eq!(result.omissions.wholesale.as_deref(), Some("scan_failed"));
    assert_eq!(result.omissions.untracked_admitted, 0);
    assert_eq!(result.omissions.untracked_omitted(), 2);
    assert_eq!(
        git_ok(
            root,
            &["show", &format!("{}:tracked.txt", result.commit.unwrap())]
        ),
        "edited"
    );
}

#[test]
fn a_scan_that_outlasts_its_bound_admits_nothing() {
    let dir = init();
    std::fs::write(dir.path().join("a.txt"), "a\n").unwrap();
    std::fs::write(dir.path().join("b.txt"), "b\n").unwrap();
    let mut rig = rig(1_000_000);
    rig.cfg.scan_budget = Duration::ZERO;
    // A zero bound is passed by the time the second file is reached.
    rig.cfg.scanner = |_| Ok(false);
    let result = take(&dir, &rig.cfg);
    assert_eq!(
        result.omissions.wholesale.as_deref(),
        Some("scan_timeout"),
        "{result:?}"
    );
    assert_eq!(result.omissions.untracked_admitted, 0);
}

// ── bounds ───────────────────────────────────────────────────────────────────

#[test]
fn more_untracked_files_than_the_cap_captures_tracked_only_and_records_both_numbers() {
    let dir = init();
    let root = dir.path();
    for i in 0..3 {
        std::fs::write(root.join(format!("u{i}.txt")), "x\n").unwrap();
    }
    let mut rig = rig(1_000_000);
    rig.cfg.max_untracked_files = 2;
    let result = take(&dir, &rig.cfg);
    assert_eq!(result.outcome, CaptureOutcome::Captured);
    assert_eq!(
        tree_names(root, &result.commit.clone().unwrap()),
        ["tracked.txt"]
    );
    let om = &result.omissions;
    assert_eq!(om.wholesale.as_deref(), Some("cap_exceeded"));
    assert_eq!((om.untracked_found, om.cap_files), (3, 2));
    assert!(om.wholesale_detail.as_deref().unwrap().contains('3'));
}

#[test]
fn more_untracked_bytes_than_the_cap_captures_tracked_only_and_records_both_numbers() {
    let dir = init();
    let root = dir.path();
    std::fs::write(root.join("a.bin"), [b'a'; 8]).unwrap();
    std::fs::write(root.join("b.bin"), [b'b'; 8]).unwrap();
    let mut rig = rig(1_000_000);
    rig.cfg.max_untracked_bytes = 10;
    let result = take(&dir, &rig.cfg);
    assert_eq!(
        tree_names(root, &result.commit.clone().unwrap()),
        ["tracked.txt"]
    );
    let om = &result.omissions;
    assert_eq!(om.wholesale.as_deref(), Some("cap_exceeded"));
    assert_eq!(om.cap_bytes, 10);
    assert!(om.found_bytes >= 16, "{om:?}");
}

// ── no-ops, skips and failures ───────────────────────────────────────────────

#[test]
fn an_unchanged_tree_writes_nothing_and_a_changed_one_writes_a_new_checkpoint() {
    let dir = init();
    let rig = rig(1_000_000);
    let first = take(&dir, &rig.cfg);
    assert_eq!(first.outcome, CaptureOutcome::Captured);
    let refs = refs_under(dir.path(), TURN_REF_PREFIX);
    let objects_before = git_ok(dir.path(), &["count-objects", "-v"]);

    let second = take(&dir, &rig.cfg);
    assert_eq!(second.outcome, CaptureOutcome::Unchanged, "{second:?}");
    assert_eq!(second.commit, first.commit);
    assert_eq!(refs_under(dir.path(), TURN_REF_PREFIX), refs);
    assert_eq!(git_ok(dir.path(), &["count-objects", "-v"]), objects_before);

    std::fs::write(dir.path().join("tracked.txt"), "changed\n").unwrap();
    let third = take(&dir, &rig.cfg);
    assert_eq!(third.outcome, CaptureOutcome::Captured);
    assert_eq!(refs_under(dir.path(), TURN_REF_PREFIX).len(), 2);
}

#[test]
fn a_new_head_with_the_same_tree_is_a_new_checkpoint() {
    let dir = init();
    let rig = rig(1_000_000);
    assert_eq!(take(&dir, &rig.cfg).outcome, CaptureOutcome::Captured);
    git_ok(
        dir.path(),
        &["commit", "-q", "--allow-empty", "-m", "empty"],
    );
    assert_eq!(take(&dir, &rig.cfg).outcome, CaptureOutcome::Captured);
}

#[test]
fn an_unborn_branch_is_skipped_with_a_reason() {
    let dir = tempfile::TempDir::new().unwrap();
    git_ok(dir.path(), &["init", "-q", "-b", "main"]);
    crate::test_support::trust_repo(dir.path());
    std::fs::write(dir.path().join("a.txt"), "a\n").unwrap();
    let rig = rig(1_000_000);
    let result = take(&dir, &rig.cfg);
    assert_eq!(result.outcome, CaptureOutcome::Skipped);
    assert!(result.reason.unwrap().contains("unborn"));
    assert!(refs_under(dir.path(), TURN_REF_PREFIX).is_empty());
    assert!(dir_is_empty(rig.index_dir.path()));
}

#[test]
fn a_parked_merge_is_skipped_and_the_conflicted_file_is_not_staged_by_the_capture() {
    let dir = init();
    let root = dir.path();
    git_ok(root, &["checkout", "-q", "-b", "other"]);
    std::fs::write(root.join("tracked.txt"), "other\n").unwrap();
    git_ok(root, &["commit", "-q", "-am", "other"]);
    git_ok(root, &["checkout", "-q", "main"]);
    std::fs::write(root.join("tracked.txt"), "main\n").unwrap();
    git_ok(root, &["commit", "-q", "-am", "main"]);
    assert!(
        crate::test_support::git_merge_in(root, &["merge", "other"]),
        "a conflict is the point"
    );
    let index_before = std::fs::read(root.join(".git/index")).unwrap();

    let rig = rig(1_000_000);
    let result = take(&dir, &rig.cfg);
    assert_eq!(result.outcome, CaptureOutcome::Skipped, "{result:?}");
    assert!(result.reason.unwrap().contains("unmerged"));
    assert!(refs_under(root, TURN_REF_PREFIX).is_empty());
    assert_eq!(
        std::fs::read(root.join(".git/index")).unwrap(),
        index_before
    );
    assert!(dir_is_empty(rig.index_dir.path()));
}

#[test]
fn the_private_index_is_removed_after_success_and_after_an_injected_failure() {
    let dir = init();
    let mut rig = rig(1_000_000);
    assert_eq!(take(&dir, &rig.cfg).outcome, CaptureOutcome::Captured);
    assert!(dir_is_empty(rig.index_dir.path()), "after success");

    std::fs::write(dir.path().join("tracked.txt"), "changed\n").unwrap();
    rig.cfg.inject_failure = Some("after_tracked");
    let failed = take(&dir, &rig.cfg);
    assert_eq!(failed.outcome, CaptureOutcome::Failed, "{failed:?}");
    assert!(failed.reason.unwrap().contains("injected"));
    assert!(dir_is_empty(rig.index_dir.path()), "after failure");
    assert_eq!(
        refs_under(dir.path(), TURN_REF_PREFIX).len(),
        1,
        "a failure writes no ref"
    );
}

#[test]
fn the_private_index_is_removed_when_a_panic_unwinds_through_it() {
    let index_dir = tempfile::TempDir::new().unwrap();
    let caught = std::panic::catch_unwind(|| {
        let temp = TempIndex::create(Some(index_dir.path())).unwrap();
        assert!(temp.path.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&temp.path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        panic!("unwind");
    });
    assert!(caught.is_err());
    assert!(dir_is_empty(index_dir.path()));
}

#[test]
fn the_private_index_carries_the_real_indexs_modified_time() {
    let dir = init();
    let real = dir.path().join(".git/index");
    // A time far from "now", so a copy stamped at copy time cannot match by luck.
    let stamp = std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1_500_000_000);
    std::fs::OpenOptions::new()
        .write(true)
        .open(&real)
        .unwrap()
        .set_modified(stamp)
        .unwrap();
    let index_dir = tempfile::TempDir::new().unwrap();
    let temp = TempIndex::create(Some(index_dir.path())).unwrap();
    assert!(temp.seed_from(&real).unwrap());
    let seeded = std::fs::metadata(&temp.path).unwrap().modified().unwrap();
    assert_eq!(seeded, stamp, "the copy keeps the source's modified time");
    assert_eq!(
        std::fs::read(&temp.path).unwrap(),
        std::fs::read(&real).unwrap(),
        "and its bytes"
    );
}

#[test]
fn untracked_files_named_env_anything_are_omitted_and_counted() {
    let dir = init();
    let root = dir.path();
    for name in [".envrc", ".env-local", ".env_prod", ".env", ".env.local"] {
        std::fs::write(root.join(name), "A=1\n").unwrap();
    }
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::write(root.join("sub/.envrc"), "A=2\n").unwrap();
    std::fs::write(root.join("environment.txt"), "not an env file\n").unwrap();
    let rig = rig(1_000_000);
    let result = take(&dir, &rig.cfg);
    assert_eq!(result.outcome, CaptureOutcome::Captured, "{result:?}");
    let names = tree_names(root, &result.commit.unwrap());
    for left_out in [
        ".envrc",
        ".env-local",
        ".env_prod",
        ".env",
        ".env.local",
        "sub/.envrc",
    ] {
        assert!(!names.contains(&left_out.to_string()), "{names:?}");
    }
    assert!(names.contains(&"environment.txt".to_string()), "{names:?}");
    assert_eq!(result.omissions.env_files, 6, "{:?}", result.omissions);
}

#[test]
fn a_worktree_with_no_index_file_is_seeded_from_head_not_from_nothing() {
    let dir = init();
    let root = dir.path();
    std::fs::remove_file(root.join(".git/index")).unwrap();
    std::fs::write(root.join("new.txt"), "n\n").unwrap();
    let rig = rig(1_000_000);
    let result = take(&dir, &rig.cfg);
    assert_eq!(result.outcome, CaptureOutcome::Captured, "{result:?}");
    let names = tree_names(root, &result.commit.unwrap());
    assert!(names.contains(&"tracked.txt".to_string()), "{names:?}");
    assert!(names.contains(&"new.txt".to_string()));
    assert!(
        !root.join(".git/index").exists(),
        "the real index is not recreated"
    );
    assert!(dir_is_empty(rig.index_dir.path()));
}

#[test]
fn a_second_request_while_one_runs_is_coalesced_and_the_first_still_finishes() {
    let dir = init();
    let canonical = std::fs::canonicalize(dir.path()).unwrap();
    let rig = rig(1_000_000);
    let held = CaptureGuard::try_acquire(&canonical).expect("free");
    assert!(CaptureGuard::try_acquire(&canonical).is_none());
    let coalesced = take(&dir, &rig.cfg);
    assert_eq!(coalesced.outcome, CaptureOutcome::Coalesced);
    assert!(refs_under(dir.path(), TURN_REF_PREFIX).is_empty());
    drop(held);
    assert_eq!(take(&dir, &rig.cfg).outcome, CaptureOutcome::Captured);
}

#[test]
fn cross_process_lock_file_coalesces_concurrent_capture_without_corrupting_refs() {
    let dir = init();
    let canonical = std::fs::canonicalize(dir.path()).unwrap();
    let rig = rig(1_000_000);

    // Simulate another process holding the advisory per-worktree lock file
    // directly inside `.git/` (without entering this process's in-memory set).
    let lock_path = canonical.join(".git").join(CAPTURE_LOCK_FILE);
    let external_lock = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .unwrap();
    external_lock.try_lock().unwrap();

    let coalesced = take(&dir, &rig.cfg);
    assert_eq!(coalesced.outcome, CaptureOutcome::Coalesced);
    assert!(refs_under(dir.path(), TURN_REF_PREFIX).is_empty());

    let _ = external_lock.unlock();
    drop(external_lock);

    let captured = take(&dir, &rig.cfg);
    assert_eq!(captured.outcome, CaptureOutcome::Captured);
    assert_eq!(refs_under(dir.path(), TURN_REF_PREFIX).len(), 1);
}

// ── refs, keys, pruning ──────────────────────────────────────────────────────

#[test]
fn the_ref_is_create_only() {
    let dir = init();
    let root = dir.path();
    let head = git_ok(root, &["rev-parse", "HEAD"]);
    let other = git_ok(
        root,
        &["commit-tree", "-p", &head, "-m", "x", "HEAD^{tree}"],
    );
    let ref_name = format!("{TURN_REF_PREFIX}0123456789abcdef/0000000000000001");
    let absent = absent_oid_for_len(head.len());
    create_ref_exclusive(root, &ref_name, &head, absent).unwrap();
    assert!(create_ref_exclusive(root, &ref_name, &other, absent).is_err());
    assert_eq!(
        git_ok(root, &["rev-parse", &ref_name]),
        head,
        "the first writer survives"
    );
}

#[test]
fn stamps_rise_even_when_the_clock_does_not() {
    let dir = init();
    let rig = rig(5_000_000);
    let first = take(&dir, &rig.cfg);
    std::fs::write(dir.path().join("tracked.txt"), "2\n").unwrap();
    let second = take(&dir, &rig.cfg);
    std::fs::write(dir.path().join("tracked.txt"), "3\n").unwrap();
    let mut earlier = rig.cfg.clone();
    earlier.now_ms = 1;
    let third = take(&dir, &earlier);
    let ids = [first.id.unwrap(), second.id.unwrap(), third.id.unwrap()];
    assert!(ids[0] < ids[1] && ids[1] < ids[2], "{ids:?}");
    assert!(ids
        .iter()
        .all(|id| id.len() == STAMP_DIGITS && valid_stamp(id)));
}

#[test]
fn pruning_keeps_the_newest_n_per_worktree() {
    let dir = init();
    let mut rig = rig(0);
    rig.cfg.max_keep = 3;
    let mut ids = Vec::new();
    for i in 0..5u64 {
        std::fs::write(dir.path().join("tracked.txt"), format!("v{i}\n")).unwrap();
        rig.cfg.now_ms = 10_000_000 + i * 1000;
        let result = take(&dir, &rig.cfg);
        assert_eq!(result.outcome, CaptureOutcome::Captured, "{result:?}");
        ids.push(result.id.unwrap());
    }
    let kept: Vec<String> = refs_under(dir.path(), TURN_REF_PREFIX)
        .into_iter()
        .map(|r| r.rsplit('/').next().unwrap().to_string())
        .collect();
    assert_eq!(kept.len(), 3, "{kept:?}");
    for id in &ids[2..] {
        assert!(kept.contains(id), "{id} newest must stay: {kept:?}");
    }
}

#[test]
fn pruning_drops_checkpoints_older_than_the_expiry_by_the_injected_clock() {
    let dir = init();
    let mut rig = rig(0);
    rig.cfg.expiry_secs = 100;
    rig.cfg.now_ms = 1_000_000;
    let old = take(&dir, &rig.cfg);
    std::fs::write(dir.path().join("tracked.txt"), "later\n").unwrap();
    rig.cfg.now_ms = 1_000_000 + 99_000;
    let young = take(&dir, &rig.cfg);
    assert_eq!(
        refs_under(dir.path(), TURN_REF_PREFIX).len(),
        2,
        "99 s old is kept"
    );
    std::fs::write(dir.path().join("tracked.txt"), "latest\n").unwrap();
    rig.cfg.now_ms = 1_000_000 + 200_000;
    let newest = take(&dir, &rig.cfg);
    assert_eq!(newest.pruned, 2, "{newest:?}");
    let left = refs_under(dir.path(), TURN_REF_PREFIX);
    assert_eq!(left, vec![newest.ref_name.unwrap()]);
    assert_ne!(old.id, young.id);
}

fn linked(dir: &tempfile::TempDir) -> tempfile::TempDir {
    let parent = tempfile::TempDir::new().unwrap();
    let path = parent.path().join("wt");
    git_ok(
        dir.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "other",
            path.to_str().unwrap(),
        ],
    );
    crate::test_support::trust_repo(&path);
    parent
}

#[test]
fn two_worktrees_of_one_repository_never_read_each_others_checkpoints() {
    let main = init();
    let parent = linked(&main);
    let wt = parent.path().join("wt");
    let rig = rig(1_000_000);

    let a = take(&main, &rig.cfg);
    std::fs::write(wt.join("only-in-wt.txt"), "w\n").unwrap();
    let b = capture_turn_checkpoint(
        wt.to_str().unwrap(),
        &CaptureRequest {
            event: TurnEvent::TurnEnd,
            session_id: None,
            label: None,
        },
        &rig.cfg,
    );
    assert_eq!(a.outcome, CaptureOutcome::Captured);
    assert_eq!(b.outcome, CaptureOutcome::Captured, "{b:?}");
    assert_ne!(a.key, b.key);
    assert_eq!(refs_under(main.path(), TURN_REF_PREFIX).len(), 2);

    let in_main = list_turn_checkpoints(&path_of(&main), 10).unwrap();
    let in_wt = list_turn_checkpoints(wt.to_str().unwrap(), 10).unwrap();
    assert_eq!(in_main.entries.len(), 1);
    assert_eq!(in_wt.entries.len(), 1);
    assert_eq!(in_main.entries[0].id, a.id.clone().unwrap());
    assert_ne!(in_main.key, in_wt.key);
    // An id from the other worktree resolves to nothing here.
    let other_id = in_wt.entries[0].id.clone();
    let main_id = in_main.entries[0].id.clone();
    if other_id != main_id {
        assert!(diff_turn_checkpoint(&path_of(&main), &other_id, None).is_err());
    }
    assert!(
        diff_turn_checkpoint(wt.to_str().unwrap(), &main_id, None).is_err() || other_id == main_id
    );
}

#[test]
fn a_detached_head_has_a_key_of_its_own() {
    let dir = init();
    let rig = rig(1_000_000);
    let on_branch = take(&dir, &rig.cfg);
    git_ok(dir.path(), &["checkout", "-q", "--detach"]);
    assert!(list_turn_checkpoints(&path_of(&dir), 10)
        .unwrap()
        .entries
        .is_empty());
    let detached = take(&dir, &rig.cfg);
    assert_eq!(detached.outcome, CaptureOutcome::Captured, "{detached:?}");
    assert_ne!(detached.key, on_branch.key);
    let listed = list_turn_checkpoints(&path_of(&dir), 10).unwrap();
    assert_eq!(listed.entries.len(), 1);
    assert_eq!(listed.entries[0].branch.as_deref(), Some("detached"));
    assert_eq!(
        worktree_key(None, Path::new("/a/.git")),
        worktree_key(None, Path::new("/a/.git"))
    );
    assert_ne!(
        worktree_key(None, Path::new("/a/.git")),
        worktree_key(None, Path::new("/b/.git"))
    );
    assert_ne!(
        worktree_key(Some("refs/heads/x"), Path::new("/a/.git")),
        worktree_key(Some("refs/heads/y"), Path::new("/a/.git"))
    );
}

// ── label, session, list, diff ───────────────────────────────────────────────

#[test]
fn labels_are_redacted_one_line_and_bounded() {
    assert_eq!(sanitize_label(""), "");
    assert_eq!(sanitize_label("  \n\t "), "");
    let messy = sanitize_label("a\u{1b}[31m\nb\tc\u{0}\u{202e}d\r\ne");
    assert!(!messy.chars().any(char::is_control), "{messy:?}");
    assert!(!messy.contains('\n'));
    let long = sanitize_label(&"x".repeat(100_000));
    assert_eq!(long.chars().count(), MAX_LABEL_CHARS);
    let multibyte = sanitize_label(&"\u{e9}".repeat(100_000));
    assert_eq!(multibyte.chars().count(), MAX_LABEL_CHARS);
    let redacted_label = sanitize_label(&format!("use {} now", secret()));
    assert!(
        !redacted_label.contains(&secret()),
        "secret token was not redacted from label"
    );
}

#[test]
fn session_ids_with_odd_characters_are_reduced_to_a_safe_alphabet() {
    assert_eq!(sanitize_session(None), "none");
    assert_eq!(sanitize_session(Some("   ")), "none");
    let odd = sanitize_session(Some("a b/../\n\u{202e}x;$(id)"));
    assert!(odd
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "._:-".contains(c) || c == '_'));
    assert_eq!(
        sanitize_session(Some(&"s".repeat(500))).len(),
        MAX_SESSION_CHARS
    );
    assert_eq!(sanitize_session(Some("abc-123_x.y:z")), "abc-123_x.y:z");
}

#[test]
fn a_hostile_label_and_session_cannot_forge_a_trailer() {
    let dir = init();
    let rig = rig(1_000_000);
    let result = take_as(
        &dir,
        &rig.cfg,
        TurnEvent::TurnStart,
        Some("s\nGitPulse-Event: turn_end"),
        Some("x\n\nGitPulse-Event: turn_end\nGitPulse-Untracked: found=999"),
    );
    assert_eq!(result.outcome, CaptureOutcome::Captured);
    let listed = list_turn_checkpoints(&path_of(&dir), 5).unwrap();
    let entry = &listed.entries[0];
    assert_eq!(entry.event.as_deref(), Some("turn_start"));
    assert_eq!(entry.omissions.untracked_found, 0);
    let session = entry.session_id.clone().unwrap();
    assert!(
        !session.contains('\n'),
        "sanitized session id must not contain a newline"
    );
    let message = git_ok(
        dir.path(),
        &["log", "-1", "--format=%B", &result.commit.unwrap()],
    );
    assert_eq!(
        message
            .lines()
            .filter(|l| l.starts_with("GitPulse-Event:"))
            .count(),
        1,
        "{message}"
    );
}

#[test]
fn an_empty_and_an_absent_label_still_make_a_checkpoint() {
    let dir = init();
    let rig = rig(1_000_000);
    let a = take_as(&dir, &rig.cfg, TurnEvent::TurnEnd, None, Some(""));
    assert_eq!(a.outcome, CaptureOutcome::Captured);
    let listed = list_turn_checkpoints(&path_of(&dir), 5).unwrap();
    assert_eq!(listed.entries[0].label, "");
    assert_eq!(listed.entries[0].event.as_deref(), Some("turn_end"));
    assert_eq!(listed.entries[0].session_id.as_deref(), Some("none"));
}

#[test]
fn list_is_newest_first_with_stats_and_says_when_it_was_cut() {
    let dir = init();
    let mut rig = rig(0);
    for i in 0..3u64 {
        std::fs::write(dir.path().join("tracked.txt"), format!("v{i}\nline\n")).unwrap();
        std::fs::write(dir.path().join(format!("n{i}.txt")), "n\n").unwrap();
        rig.cfg.now_ms = 20_000_000 + i * 1000;
        assert_eq!(take(&dir, &rig.cfg).outcome, CaptureOutcome::Captured);
    }
    let all = list_turn_checkpoints(&path_of(&dir), 10).unwrap();
    assert_eq!(all.total, 3);
    assert!(!all.truncated);
    assert!(all.entries[0].id > all.entries[1].id && all.entries[1].id > all.entries[2].id);
    // Oldest: against its parent commit (tracked.txt edited, n0.txt added).
    assert_eq!(all.entries[2].files, 2);
    assert!(all.entries[2].additions >= 3);
    // Newer ones are against the previous checkpoint: one new file, one edit.
    assert_eq!(all.entries[0].files, 2);
    assert_eq!(all.entries[0].created_at, 20_002);
    assert!(all.entries.iter().all(|e| e.stats_complete));

    let cut = list_turn_checkpoints(&path_of(&dir), 2).unwrap();
    assert_eq!(cut.entries.len(), 2);
    assert_eq!(cut.total, 3);
    assert!(cut.truncated);
    assert_eq!(
        cut.entries[1].files, all.entries[1].files,
        "the baseline sits past the page"
    );
    assert_eq!(
        list_turn_checkpoints(&path_of(&dir), 0)
            .unwrap()
            .entries
            .len(),
        1
    );
    assert!(
        list_turn_checkpoints(&path_of(&dir), 10_000)
            .unwrap()
            .entries
            .len()
            <= MAX_LIST_LIMIT
    );
    assert_eq!(MAX_LIST_LIMIT, 200);

    let page1 = list_turn_checkpoints_page(&path_of(&dir), 2, 0).unwrap();
    assert_eq!(page1.total, 3);
    assert!(page1.has_more);
    assert!(page1.truncated);
    assert_eq!(page1.next_offset, 2);
    assert_eq!(page1.entries.len(), 2);
    assert_eq!(page1.entries[0].id, all.entries[0].id);
    assert_eq!(page1.entries[1].id, all.entries[1].id);
    assert_eq!(page1.entries[1].files, all.entries[1].files);

    let page2 = list_turn_checkpoints_page(&path_of(&dir), 2, page1.next_offset).unwrap();
    assert_eq!(page2.total, 3);
    assert!(!page2.has_more);
    assert!(!page2.truncated);
    assert_eq!(page2.next_offset, 3);
    assert_eq!(page2.entries.len(), 1);
    assert_eq!(page2.entries[0].id, all.entries[2].id);
    assert_eq!(page2.entries[0].files, all.entries[2].files);

    let past_end = list_turn_checkpoints_page(&path_of(&dir), 2, 10).unwrap();
    assert_eq!(past_end.total, 3);
    assert!(past_end.entries.is_empty());
    assert!(!past_end.has_more);
    assert_eq!(past_end.next_offset, 3);
}

#[test]
fn diff_shows_the_checkpoint_against_its_parent_or_against_another_checkpoint() {
    let dir = init();
    let mut rig = rig(30_000_000);
    std::fs::write(dir.path().join("tracked.txt"), "first\n").unwrap();
    let first = take(&dir, &rig.cfg);
    std::fs::write(dir.path().join("tracked.txt"), "second\n").unwrap();
    rig.cfg.now_ms += 1000;
    let second = take(&dir, &rig.cfg);

    let to_parent =
        diff_turn_checkpoint(&path_of(&dir), &second.id.clone().unwrap(), None).unwrap();
    assert!(to_parent.patch.contains("+second"), "{}", to_parent.patch);
    assert!(to_parent.patch.contains("-base"));
    assert!(!to_parent.truncated);

    let between = diff_turn_checkpoint(
        &path_of(&dir),
        &second.id.unwrap(),
        Some(&first.id.unwrap()),
    )
    .unwrap();
    assert!(between.patch.contains("-first") && between.patch.contains("+second"));
    assert!(!between.patch.contains("-base"));

    for bad in [
        "",
        "abc",
        "../x",
        "99999999999999999999999",
        "0000000000000001",
    ] {
        assert!(
            diff_turn_checkpoint(&path_of(&dir), bad, None).is_err(),
            "{bad:?}"
        );
    }
}

#[test]
fn diff_output_is_bounded_and_redacted() {
    let dir = init();
    let rig = rig(40_000_000);
    let big: String = (0..40_000).map(|i| format!("line number {i}\n")).collect();
    assert!(big.len() > MAX_DIFF_BYTES);
    std::fs::write(
        dir.path().join("tracked.txt"),
        format!("{big}key = {}\n", secret()),
    )
    .unwrap();
    let taken = take(&dir, &rig.cfg);
    let diff = diff_turn_checkpoint(&path_of(&dir), &taken.id.unwrap(), None).unwrap();
    assert!(diff.truncated);
    assert!(
        diff.patch.len() <= MAX_DIFF_BYTES + 64,
        "{}",
        diff.patch.len()
    );

    let dir2 = init();
    std::fs::write(
        dir2.path().join("tracked.txt"),
        format!("key = {}\n", secret()),
    )
    .unwrap();
    let taken = take(&dir2, &rig.cfg);
    let diff = diff_turn_checkpoint(&path_of(&dir2), &taken.id.unwrap(), None).unwrap();
    assert!(diff.redacted);
    assert!(!diff.patch.contains(&secret()));
}

#[test]
fn diff_redacts_multiline_pem_private_key_blocks() {
    let cases = [
        ("RSA", "rsa_cp_body_line_1", "rsa_cp_body_line_2"),
        ("EC", "ec_cp_body_line_1", "ec_cp_body_line_2"),
        (
            "OPENSSH",
            "openssh_cp_body_line_1",
            "openssh_cp_body_line_2",
        ),
    ];
    for (idx, (label, line1, line2)) in cases.iter().enumerate() {
        let dir = init();
        let rig = rig(41_000_000 + (idx as u64) * 1_000);
        let pem = format!(
            "-----BEGIN {label} PRIVATE KEY-----\n{line1}\n{line2}\n-----END {label} PRIVATE KEY-----\n"
        );
        std::fs::write(
            dir.path().join("tracked.txt"),
            format!("before\n{pem}after\n"),
        )
        .unwrap();
        let taken = take(&dir, &rig.cfg);
        let diff = diff_turn_checkpoint(&path_of(&dir), &taken.id.unwrap(), None).unwrap();
        assert!(diff.redacted, "expected redacted=true for {label} PEM");
        assert!(
            !diff.patch.contains(line1) && !diff.patch.contains(line2),
            "{label} PEM body leaked in checkpoint diff: {}",
            diff.patch
        );
        assert!(
            diff.patch.contains("<private key redacted>"),
            "expected placeholder in checkpoint diff for {label} PEM: {}",
            diff.patch
        );
    }
}

#[test]
fn diff_output_scrubs_multiline_pem_private_key_blocks() {
    let dir = init();
    let rig = rig(40_000_000);
    let pem_head = concat!("-----BEGIN EC PRIVATE", " KEY-----");
    let pem_end = concat!("-----END EC PRIVATE", " KEY-----");
    let body1 = "MHcCAQEEIExampleEcPrivateKeyBodyLineOne1234567890";
    let body2 = "oAoGCCqGSM49AwEHoUQDQgAEExampleEcKeyBodyLineTwo==";
    std::fs::write(
        dir.path().join("tracked.txt"),
        format!("{pem_head}\n{body1}\n{body2}\n{pem_end}\nafter-key-marker\n"),
    )
    .unwrap();
    let taken = take(&dir, &rig.cfg);
    let diff = diff_turn_checkpoint(&path_of(&dir), &taken.id.unwrap(), None).unwrap();
    assert!(diff.redacted);
    assert!(
        !diff.patch.contains(body1),
        "PEM body1 leaked: {}",
        diff.patch
    );
    assert!(
        !diff.patch.contains(body2),
        "PEM body2 leaked: {}",
        diff.patch
    );
    assert!(
        !diff.patch.contains(pem_end),
        "PEM footer leaked: {}",
        diff.patch
    );
    assert!(
        diff.patch.contains("+after-key-marker"),
        "line after PEM block should survive: {}",
        diff.patch
    );
    assert!(!dc_redact::contains_secret(&diff.patch));
}

#[test]
fn list_and_diff_per_file_handles_large_turns_over_max_diff_bytes() {
    let dir = init();
    let root = dir.path();
    std::fs::write(root.join("a_huge.txt"), "seed\n").unwrap();
    std::fs::write(root.join("z_small.txt"), "seed\n").unwrap();
    git_ok(root, &["add", "a_huge.txt", "z_small.txt"]);
    git_ok(root, &["commit", "-q", "-m", "seed tracked files"]);

    let rig = rig(41_000_000);
    let big: String = (0..40_000).map(|i| format!("alpha line {i}\n")).collect();
    assert!(big.len() > MAX_DIFF_BYTES);
    std::fs::write(root.join("a_huge.txt"), &big).unwrap();
    std::fs::write(
        root.join("z_small.txt"),
        format!("tail change\ntoken = {}\n", secret()),
    )
    .unwrap();

    let taken = take(&dir, &rig.cfg);
    let id = taken.id.unwrap();

    // Combined diff is truncated before z_small.txt, but per-file API lists and loads both.
    let combined = diff_turn_checkpoint(&path_of(&dir), &id, None).unwrap();
    assert!(combined.truncated);
    assert!(!combined.patch.contains("tail change"));

    let file_list = list_turn_checkpoint_files(&path_of(&dir), &id, None).unwrap();
    assert!(!file_list.truncated);
    let paths: Vec<&str> = file_list.files.iter().map(|f| f.path.as_str()).collect();
    assert!(paths.contains(&"a_huge.txt"), "{paths:?}");
    assert!(paths.contains(&"z_small.txt"), "{paths:?}");

    let small_diff =
        diff_turn_checkpoint_file(&path_of(&dir), &id, None, "z_small.txt", None).unwrap();
    assert!(!small_diff.truncated);
    assert!(small_diff.redacted);
    assert!(small_diff.patch.contains("+tail change"));
    assert!(!small_diff.patch.contains(&secret()));

    let huge_diff =
        diff_turn_checkpoint_file(&path_of(&dir), &id, None, "a_huge.txt", None).unwrap();
    assert!(huge_diff.truncated);
    assert!(huge_diff.patch.len() <= MAX_DIFF_BYTES + 64);

    // Path traversal is rejected.
    assert!(diff_turn_checkpoint_file(&path_of(&dir), &id, None, "../outside.txt", None).is_err());
    assert!(
        diff_turn_checkpoint_file(&path_of(&dir), &id, None, "z_small.txt", Some("../x")).is_err()
    );
}

#[test]
fn turn_checkpoint_detects_renames_in_numstat_file_list_and_diffs() {
    let dir = init();
    let root = dir.path();
    let content = (0..20)
        .map(|i| format!("stable line {i}\n"))
        .collect::<String>();
    std::fs::write(root.join("before_rename.txt"), &content).unwrap();
    git_ok(root, &["add", "before_rename.txt"]);
    git_ok(root, &["commit", "-q", "-m", "add rename fixture"]);

    // Rename with a small edit.
    std::fs::remove_file(root.join("before_rename.txt")).unwrap();
    std::fs::write(
        root.join("after_rename.txt"),
        format!("{content}added after rename\n"),
    )
    .unwrap();

    let rig = rig(42_000_000);
    let taken = take(&dir, &rig.cfg);
    let id = taken.id.unwrap();

    // numstat with -M counts the rename as 1 file, not 2 (delete + add).
    let listed = list_turn_checkpoints(&path_of(&dir), 10).unwrap();
    assert_eq!(listed.entries[0].files, 1);
    assert_eq!(listed.entries[0].additions, 1);
    assert_eq!(listed.entries[0].deletions, 0);

    // File list reports paired rename entry.
    let files = list_turn_checkpoint_files(&path_of(&dir), &id, None).unwrap();
    assert_eq!(files.files.len(), 1);
    let entry = &files.files[0];
    assert_eq!(entry.status, "renamed");
    assert_eq!(entry.old_path.as_deref(), Some("before_rename.txt"));
    assert_eq!(entry.path, "after_rename.txt");
    assert_eq!(entry.additions, 1);
    assert_eq!(entry.deletions, 0);

    // Combined diff with -M emits rename headers instead of delete+add.
    let combined = diff_turn_checkpoint(&path_of(&dir), &id, None).unwrap();
    assert!(combined.patch.contains("rename from before_rename.txt"));
    assert!(combined.patch.contains("rename to after_rename.txt"));

    // Per-file diff pairs the rename both with and without explicit old_path.
    let with_old = diff_turn_checkpoint_file(
        &path_of(&dir),
        &id,
        None,
        "after_rename.txt",
        Some("before_rename.txt"),
    )
    .unwrap();
    assert!(with_old.patch.contains("rename from before_rename.txt"));
    assert!(with_old.patch.contains("rename to after_rename.txt"));
    assert!(with_old.patch.contains("+added after rename"));

    let without_old =
        diff_turn_checkpoint_file(&path_of(&dir), &id, None, "after_rename.txt", None).unwrap();
    assert!(without_old.patch.contains("rename from before_rename.txt"));
    assert!(without_old.patch.contains("rename to after_rename.txt"));
    assert!(without_old.patch.contains("+added after rename"));
}

// ── adversarial worktrees ────────────────────────────────────────────────────

#[cfg(unix)]
#[test]
fn a_fifo_a_symlink_an_unreadable_and_a_huge_file_among_the_untracked_do_not_stall_or_leak() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let dir = init();
    let root = dir.path();
    let fifo = std::ffi::CString::new(root.join("pipe").to_str().unwrap()).unwrap();
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
    symlink("tracked.txt", root.join("link")).unwrap();
    symlink("/definitely/not/here", root.join("dangling")).unwrap();
    std::fs::write(
        root.join("big.bin"),
        vec![0u8; (MAX_SCAN_FILE_BYTES + 1) as usize],
    )
    .unwrap();
    std::fs::write(root.join("locked.txt"), "x\n").unwrap();
    std::fs::set_permissions(
        root.join("locked.txt"),
        std::fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    std::fs::write(root.join("fine.txt"), "ok\n").unwrap();
    // A name with every awkward byte git allows.
    std::fs::write(root.join("sp ace \u{201c}q\u{201d} \u{4e2d}.txt"), "z\n").unwrap();

    let rig = rig(1_000_000);
    let path = path_of(&dir);
    let cfg = rig.cfg.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let result = capture_turn_checkpoint(
            &path,
            &CaptureRequest {
                event: TurnEvent::TurnEnd,
                session_id: None,
                label: None,
            },
            &cfg,
        );
        let _ = tx.send(result);
    });
    let result = rx
        .recv_timeout(Duration::from_secs(60))
        .expect("a FIFO among the untracked files must not stall the capture");
    std::fs::set_permissions(
        root.join("locked.txt"),
        std::fs::Permissions::from_mode(0o600),
    )
    .unwrap();
    assert_eq!(result.outcome, CaptureOutcome::Captured, "{result:?}");

    let names = tree_names(root, &result.commit.clone().unwrap());
    for kept in [
        "fine.txt",
        "link",
        "dangling",
        "sp ace \u{201c}q\u{201d} \u{4e2d}.txt",
    ] {
        assert!(names.contains(&kept.to_string()), "{kept} in {names:?}");
    }
    assert!(!names.contains(&"pipe".to_string()));
    assert!(
        !names.contains(&"big.bin".to_string()),
        "too large to scan: omitted"
    );
    let mode = git_ok(root, &["ls-tree", &result.commit.unwrap(), "link"]);
    assert!(
        mode.starts_with("120000"),
        "a symlink is stored as a link: {mode}"
    );
    // big.bin is too large to scan; the FIFO always, and locked.txt unless the
    // tests run as root, are not readable regular files.
    assert_eq!(result.omissions.too_large, 1, "{:?}", result.omissions);
    assert!(
        result.omissions.unreadable_or_special >= 1,
        "{:?}",
        result.omissions
    );
    assert!(dir_is_empty(rig.index_dir.path()));
}

#[test]
fn an_untracked_file_that_vanishes_between_the_scan_and_the_staging_does_not_fail_the_capture() {
    let dir = init();
    let root = dir.path().to_path_buf();
    std::fs::write(root.join("keep.txt"), "k\n").unwrap();
    std::fs::write(root.join("vanish.txt"), "v\n").unwrap();
    let mut rig = rig(1_000_000);
    // The scanner runs after the listing and before the staging.
    static VANISH: OnceLock<PathBuf> = OnceLock::new();
    VANISH.get_or_init(|| root.join("vanish.txt"));
    rig.cfg.scanner = |_| {
        if let Some(path) = VANISH.get() {
            let _ = std::fs::remove_file(path);
        }
        Ok(false)
    };
    let result = take(&dir, &rig.cfg);
    assert_eq!(result.outcome, CaptureOutcome::Captured, "{result:?}");
    let names = tree_names(&root, &result.commit.unwrap());
    assert!(names.contains(&"keep.txt".to_string()));
    assert!(!names.contains(&"vanish.txt".to_string()));
}

#[test]
fn gitpulse_state_nested_repos_and_symlinked_ignores_are_counted_not_captured() {
    let dir = init();
    let root = dir.path();
    std::fs::create_dir(root.join(".devcouncil")).unwrap();
    std::fs::write(root.join(".devcouncil/ledger.sqlite"), "db").unwrap();
    std::fs::create_dir(root.join(".devmap")).unwrap();
    std::fs::write(root.join(".devmap/repo_map.json"), "{}").unwrap();
    assert!(
        !super::working_tree_has_user_changes(root).expect("working_tree_has_user_changes"),
        ".devcouncil and .devmap untracked state must not mark working tree dirty"
    );
    std::fs::create_dir(root.join("nested")).unwrap();
    git_ok(&root.join("nested"), &["init", "-q"]);
    std::fs::write(root.join("nested/f.txt"), "f\n").unwrap();
    let rig = rig(1_000_000);
    let result = take(&dir, &rig.cfg);
    assert_eq!(result.omissions.tool_state, 2, "{:?}", result.omissions);
    assert_eq!(result.omissions.nested_repos, 1);
    let names = tree_names(root, &result.commit.unwrap());
    assert_eq!(names, vec!["tracked.txt".to_string()]);
}

// ── the app handler and the mailbox ──────────────────────────────────────────

// The handler and its requests exist on macOS only (`desktop::instance`).
#[cfg(target_os = "macos")]
fn request(root: &Path, event: &str) -> crate::desktop::instance::Request {
    crate::desktop::instance::Request::RecordTurnCheckpoint {
        id: "turn-test-1".into(),
        cwd: root.to_str().unwrap().into(),
        session_id: Some("sess-9".into()),
        event: event.into(),
        label: Some("a label".into()),
    }
}

/// The handler with the setting on, without reading the developer's real
/// `tools.json`.
#[cfg(target_os = "macos")]
fn serve_on(request: &crate::desktop::instance::Request) -> Result<serde_json::Value, String> {
    serve_turn_checkpoint_with(request, &|_| true)
}

#[cfg(target_os = "macos")]
#[test]
fn the_app_refuses_to_capture_when_the_setting_is_off() {
    let dir = init();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::write(root.join("new.txt"), "n\n").unwrap();
    for event in ["turn_start", "turn_end"] {
        let reply = serve_turn_checkpoint_with(&request(&root, event), &|_| false).unwrap();
        assert_eq!(reply["outcome"], "skipped", "{reply}");
        assert!(
            reply["reason"]
                .as_str()
                .unwrap()
                .contains("turn checkpoints are off"),
            "{reply}"
        );
        assert!(reply["commit"].is_null(), "{reply}");
    }
    assert!(
        refs_under(&root, TURN_REF_PREFIX).is_empty(),
        "no ref is written while the setting is off"
    );
    let rows = crate::ledger::tail(root.to_str().unwrap(), 0, 100)
        .unwrap()
        .into_iter()
        .filter(|e| e.action == crate::ledger::TURN_CHECKPOINT_ACTION)
        .count();
    assert_eq!(rows, 0, "an off setting leaves no ledger row either");

    // No git process: a directory that is not a repository is answered
    // `skipped` for being off, not failed for being unreadable by git.
    let nowhere = tempfile::TempDir::new().unwrap();
    let nowhere_root = std::fs::canonicalize(nowhere.path()).unwrap();
    let reply =
        serve_turn_checkpoint_with(&request(&nowhere_root, "turn_start"), &|_| false).unwrap();
    assert_eq!(reply["outcome"], "skipped");
    assert!(reply["reason"].as_str().unwrap().contains("are off"));

    // The same request with the setting on is served.
    let reply = serve_turn_checkpoint_with(&request(&root, "turn_start"), &|_| true).unwrap();
    assert_eq!(reply["outcome"], "captured", "{reply}");
}

#[cfg(target_os = "macos")]
#[test]
fn every_attempt_that_reaches_the_app_leaves_one_ledger_row_with_its_outcome() {
    let dir = init();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    std::fs::write(root.join("new.txt"), "n\n").unwrap();
    let reply = serve_on(&request(&root, "turn_start")).unwrap();
    assert_eq!(reply["outcome"], "captured");
    let again = serve_on(&request(&root, "turn_end")).unwrap();
    assert_eq!(again["outcome"], "unchanged");

    let unborn = tempfile::TempDir::new().unwrap();
    git_ok(unborn.path(), &["init", "-q", "-b", "main"]);
    crate::test_support::trust_repo(unborn.path());
    let unborn_root = std::fs::canonicalize(unborn.path()).unwrap();
    let skipped = serve_on(&request(&unborn_root, "turn_start")).unwrap();
    assert_eq!(skipped["outcome"], "skipped");

    let rows = |repo: &Path| -> Vec<crate::ledger::LedgerEvent> {
        crate::ledger::tail(repo.to_str().unwrap(), 0, 100)
            .unwrap()
            .into_iter()
            .filter(|e| e.action == crate::ledger::TURN_CHECKPOINT_ACTION)
            .collect()
    };
    let rows_main = rows(&root);
    assert_eq!(rows_main.len(), 2, "{rows_main:?}");
    assert_eq!(rows_main[0].outcome, "ok");
    assert_eq!(rows_main[0].session_id.as_deref(), Some("sess-9"));
    assert!(rows_main[0]
        .after_ref
        .as_deref()
        .unwrap()
        .starts_with(TURN_REF_PREFIX));
    let detail: serde_json::Value =
        serde_json::from_str(rows_main[0].detail_json.as_deref().unwrap()).unwrap();
    assert_eq!(detail["checkpoint"], "captured");
    assert_eq!(detail["omissions"]["untracked_admitted"], 1);
    let unchanged: serde_json::Value =
        serde_json::from_str(rows_main[1].detail_json.as_deref().unwrap()).unwrap();
    assert_eq!(unchanged["checkpoint"], "unchanged");

    let rows_unborn = rows(&unborn_root);
    assert_eq!(rows_unborn.len(), 1);
    assert_eq!(
        rows_unborn[0].outcome, "failed",
        "a skipped attempt never reads as ok"
    );
    let skipped_detail: serde_json::Value =
        serde_json::from_str(rows_unborn[0].detail_json.as_deref().unwrap()).unwrap();
    assert_eq!(skipped_detail["checkpoint"], "skipped");
    assert!(skipped_detail["reason"]
        .as_str()
        .unwrap()
        .contains("unborn"));
}

#[cfg(target_os = "macos")]
#[test]
fn an_unknown_event_is_refused_by_the_handler() {
    let dir = init();
    assert!(serve_on(&request(dir.path(), "turn_middle")).is_err());
    assert!(request(dir.path(), "turn_middle").validate().is_err());
    assert!(request(dir.path(), "turn_end").validate().is_ok());
    let relative = crate::desktop::instance::Request::RecordTurnCheckpoint {
        id: "x".into(),
        cwd: "relative/path".into(),
        session_id: None,
        event: "turn_end".into(),
        label: None,
    };
    assert!(relative.validate().is_err());
    let oversized = crate::desktop::instance::Request::RecordTurnCheckpoint {
        id: "x".into(),
        cwd: dir.path().to_str().unwrap().into(),
        session_id: None,
        event: "turn_end".into(),
        label: Some("l".repeat(100_000)),
    };
    assert!(oversized.validate().is_err());
}

#[cfg(target_os = "macos")]
mod mailbox {
    use super::*;
    use crate::desktop::instance::{claim, reach_owner, Claim, SOCKET_FILE};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    fn primary(profile: &Path) -> crate::desktop::instance::Primary {
        match claim(profile, Duration::from_secs(2)) {
            Claim::Primary(primary) => primary,
            _ => panic!("expected to own the mailbox"),
        }
    }

    #[test]
    fn the_owner_answers_a_request_on_its_connection_and_coalesces_a_second() {
        let profile = tempfile::tempdir().unwrap();
        let owner = primary(profile.path());
        owner.attach_turn_checkpointer(Arc::new(serve_on));
        let dir = init();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let reply = reach_owner(profile.path(), Duration::from_secs(2))
            .expect("owner")
            .record_turn_checkpoint(&request(&root, "turn_start"), Duration::from_secs(30))
            .unwrap();
        assert_eq!(reply["outcome"], "captured", "{reply}");

        let held = CaptureGuard::try_acquire(&root).unwrap();
        let reply = reach_owner(profile.path(), Duration::from_secs(2))
            .expect("owner")
            .record_turn_checkpoint(&request(&root, "turn_end"), Duration::from_secs(30))
            .unwrap();
        assert_eq!(reply["outcome"], "coalesced", "{reply}");
        drop(held);
        assert_eq!(refs_under(dir.path(), TURN_REF_PREFIX).len(), 1);
    }

    #[test]
    fn an_owner_without_the_sink_refuses_cleanly() {
        let profile = tempfile::tempdir().unwrap();
        let _owner = primary(profile.path());
        let dir = init();
        let started = std::time::Instant::now();
        let err = reach_owner(profile.path(), Duration::from_secs(2))
            .expect("owner")
            .record_turn_checkpoint(&request(dir.path(), "turn_start"), Duration::from_secs(10))
            .unwrap_err();
        assert!(err.contains("not attached"), "{err}");
        assert!(started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(5)));
    }

    /// The other mixed-version direction: an owner that does not know the
    /// request's `kind` (an older app) refuses the frame with an answer, does
    /// not hang, and keeps serving what it does know.
    #[test]
    fn an_owner_that_does_not_know_the_kind_refuses_without_hanging_or_dying() {
        let profile = tempfile::tempdir().unwrap();
        let owner = primary(profile.path());
        owner.attach_turn_checkpointer(Arc::new(serve_on));
        let mut stream = UnixStream::connect(profile.path().join(SOCKET_FILE)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut hello = String::new();
        reader.read_line(&mut hello).unwrap();
        let version = serde_json::from_str::<serde_json::Value>(&hello).unwrap()["v"].clone();
        let frame = serde_json::json!({
            "v": version,
            "request": {"kind": "record_turn_checkpoint_from_the_future", "id": "x"}
        });
        writeln!(stream, "{frame}").unwrap();
        let mut ack = String::new();
        reader.read_line(&mut ack).unwrap();
        let ack: serde_json::Value = serde_json::from_str(&ack).unwrap();
        assert_eq!(ack["accepted"], false, "{ack}");
        assert!(ack["reason"]
            .as_str()
            .unwrap()
            .contains("malformed request"));

        let dir = init();
        let reply = reach_owner(profile.path(), Duration::from_secs(2))
            .expect("the owner survives")
            .record_turn_checkpoint(&request(dir.path(), "turn_start"), Duration::from_secs(30))
            .unwrap();
        assert_eq!(reply["outcome"], "captured");
    }
}

// ── restore ──────────────────────────────────────────────────────────────────

#[test]
fn restore_turn_checkpoint_restores_tracked_contents_keeps_branch_attached_and_snapshots() {
    let dir = init();
    let root = dir.path();
    std::fs::write(root.join("extra.txt"), "extra-v1\n").unwrap();
    git_ok(root, &["add", "extra.txt"]);
    git_ok(root, &["commit", "-q", "-m", "add extra"]);

    let rig = rig(1_000_000);
    let captured = take(&dir, &rig.cfg);
    assert_eq!(captured.outcome, CaptureOutcome::Captured, "{captured:?}");
    let checkpoint_ref = captured.ref_name.clone().unwrap();
    let checkpoint_tree = captured.tree.clone().unwrap();

    // Advance branch cleanly (clean worktree so `force = false` is allowed):
    // mutate tracked.txt and delete extra.txt in a follow-up commit.
    std::fs::write(root.join("tracked.txt"), "mutated\n").unwrap();
    std::fs::remove_file(root.join("extra.txt")).unwrap();
    git_ok(root, &["add", "-A"]);
    git_ok(root, &["commit", "-q", "-m", "mutate and delete"]);
    let head_before = git_ok(root, &["rev-parse", "HEAD"]);
    assert_eq!(
        git_ok(root, &["symbolic-ref", "-q", "HEAD"]),
        "refs/heads/main"
    );

    let restored = restore_turn_checkpoint(root, root, &checkpoint_ref, false).unwrap();
    assert_eq!(restored.checkpoint_ref, checkpoint_ref);
    assert_eq!(restored.tree, checkpoint_tree);
    assert_eq!(restored.branch.as_deref(), Some("refs/heads/main"));
    assert_eq!(restored.head_before.as_deref(), Some(head_before.as_str()));
    assert_eq!(restored.head_after.as_deref(), Some(head_before.as_str()));
    assert!(!restored.forced);
    assert!(restored.op_snapshot_ref.starts_with("refs/gitpulse/ops/"));

    // Exact tracked contents restored.
    assert_eq!(
        std::fs::read_to_string(root.join("tracked.txt")).unwrap(),
        "base\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("extra.txt")).unwrap(),
        "extra-v1\n"
    );
    // Branch remains attached (never detached).
    assert_eq!(
        git_ok(root, &["symbolic-ref", "-q", "HEAD"]),
        "refs/heads/main"
    );
    assert_eq!(git_ok(root, &["rev-parse", "HEAD"]), head_before);
    // Pre-restore op snapshot exists and points to pre-restore HEAD.
    let op_refs = refs_under(root, crate::engine::git_writer::OP_REF_PREFIX);
    assert!(op_refs.contains(&restored.op_snapshot_ref), "{op_refs:?}");
    let snapshots =
        crate::engine::git_writer::GitWriter::list_op_snapshots(&path_of(&dir), 10).unwrap();
    assert_eq!(snapshots.entries[0].op_ref, restored.op_snapshot_ref);
    assert_eq!(
        snapshots.entries[0].head_oid.as_deref(),
        Some(head_before.as_str())
    );
}

#[test]
fn restore_turn_checkpoint_with_force_overwrites_dirty_mutations_and_deletions() {
    let dir = init();
    let root = dir.path();
    let rig = rig(2_000_000);
    let captured = take(&dir, &rig.cfg);
    let checkpoint_ref = captured.ref_name.unwrap();

    // Mutate and delete uncommitted working tree state.
    std::fs::write(root.join("tracked.txt"), "dirty-edit\n").unwrap();
    let err = restore_turn_checkpoint(root, root, &checkpoint_ref, false).unwrap_err();
    assert!(
        err.contains("uncommitted") || err.contains("force"),
        "{err}"
    );
    assert!(
        refs_under(root, crate::engine::git_writer::OP_REF_PREFIX).is_empty(),
        "refused restore must not write an op snapshot"
    );

    std::fs::remove_file(root.join("tracked.txt")).unwrap();
    let forced = restore_turn_checkpoint(root, root, &checkpoint_ref, true).unwrap();
    assert!(forced.forced);
    assert_eq!(
        std::fs::read_to_string(root.join("tracked.txt")).unwrap(),
        "base\n"
    );
    assert_eq!(
        git_ok(root, &["symbolic-ref", "-q", "HEAD"]),
        "refs/heads/main"
    );
    let snapshots =
        crate::engine::git_writer::GitWriter::list_op_snapshots(&path_of(&dir), 10).unwrap();
    assert_eq!(snapshots.entries[0].op_ref, forced.op_snapshot_ref);
    assert!(
        snapshots.entries[0].stash_oid.is_some(),
        "dirty pre-restore worktree must be pinned via stash_oid in op snapshot"
    );
}

#[test]
fn restore_turn_checkpoint_refuses_bad_refs_decoys_and_parked_ops() {
    let dir = init();
    let root = dir.path();
    let rig = rig(3_000_000);
    let captured = take(&dir, &rig.cfg);
    let valid_ref = captured.ref_name.unwrap();

    // Non-turns refs, DWIM decoys, prefix collisions, and >1024-byte refs are all refused.
    let overlong = format!("{TURN_REF_PREFIX}{}", "a".repeat(1025));
    let prefix_only = valid_ref.rsplit_once('/').unwrap().0.to_string();
    for bad_ref in [
        "HEAD",
        "main",
        "refs/heads/main",
        "refs/gitpulse/ops/1",
        "refs/heads/refs/gitpulse/turns/abc/1",
        "refs/gitpulse/turns/refs/heads/main",
        "refs/gitpulse/turns/",
        "refs/gitpulse/turns/../heads/main",
        &overlong,
        &prefix_only,
    ] {
        let err = restore_turn_checkpoint(root, root, bad_ref, true).unwrap_err();
        assert!(!err.is_empty(), "expected refusal for {bad_ref:?}");
    }

    // Parked op (merge in progress) must be refused even with force = true.
    git_ok(root, &["checkout", "-q", "-b", "other"]);
    std::fs::write(root.join("tracked.txt"), "other\n").unwrap();
    git_ok(root, &["commit", "-q", "-am", "other"]);
    git_ok(root, &["checkout", "-q", "main"]);
    std::fs::write(root.join("tracked.txt"), "main\n").unwrap();
    git_ok(root, &["commit", "-q", "-am", "main"]);
    assert!(
        crate::test_support::git_merge_in(root, &["merge", "other"]),
        "expected merge conflict"
    );
    let parked_err = restore_turn_checkpoint(root, root, &valid_ref, true).unwrap_err();
    assert!(
        parked_err.contains("in progress") || parked_err.contains("merge"),
        "{parked_err}"
    );
}

#[test]
fn restore_turn_checkpoint_works_for_linked_worktree_without_detaching_head() {
    let main = init();
    let parent = linked(&main);
    let wt = parent.path().join("wt");
    std::fs::write(wt.join("wt.txt"), "wt-v1\n").unwrap();
    git_ok(&wt, &["add", "wt.txt"]);
    git_ok(&wt, &["commit", "-q", "-m", "wt v1"]);

    let rig = rig(4_000_000);
    let captured = capture_turn_checkpoint(
        wt.to_str().unwrap(),
        &CaptureRequest {
            event: TurnEvent::TurnEnd,
            session_id: Some("sess-wt"),
            label: Some("wt checkpoint"),
        },
        &rig.cfg,
    );
    assert_eq!(captured.outcome, CaptureOutcome::Captured, "{captured:?}");
    let wt_ref = captured.ref_name.unwrap();

    std::fs::write(wt.join("wt.txt"), "wt-v2\n").unwrap();
    git_ok(&wt, &["commit", "-q", "-am", "wt v2"]);
    let head_before = git_ok(&wt, &["rev-parse", "HEAD"]);

    let restored = restore_turn_checkpoint(main.path(), &wt, &wt_ref, false).unwrap();
    assert_eq!(restored.branch.as_deref(), Some("refs/heads/other"));
    assert_eq!(restored.head_after.as_deref(), Some(head_before.as_str()));
    assert_eq!(
        std::fs::read_to_string(wt.join("wt.txt")).unwrap(),
        "wt-v1\n"
    );
    assert_eq!(
        git_ok(&wt, &["symbolic-ref", "-q", "HEAD"]),
        "refs/heads/other"
    );
}

#[test]
fn list_since_by_key_matches_full_list_stats_respects_watermark_and_isolates_branches() {
    let dir = init();
    let root = dir.path();
    let mut rig = rig(0);
    for i in 0..3u64 {
        std::fs::write(root.join("tracked.txt"), format!("v{i}\nline\n")).unwrap();
        std::fs::write(root.join(format!("f{i}.txt")), format!("c{i}\n")).unwrap();
        rig.cfg.now_ms = 20_000_000 + i * 1_000;
        assert_eq!(take(&dir, &rig.cfg).outcome, CaptureOutcome::Captured);
    }

    let all = list_turn_checkpoints(&path_of(&dir), 10).unwrap();
    assert_eq!(all.entries.len(), 3);
    let main_key = all.key.clone();

    // Watermark set to the oldest checkpoint: returns the 2 newest with exact
    // numstat parity against their true predecessors in the full window.
    let partial =
        list_turn_checkpoints_since_by_key(&path_of(&dir), 10, |_| Some(20_000_000)).unwrap();
    assert_eq!(partial.entries.len(), 2);
    assert_eq!(partial.total, 3);
    for (got, expected) in partial.entries.iter().zip(all.entries.iter().take(2)) {
        assert_eq!(got.id, expected.id);
        assert_eq!(got.files, expected.files);
        assert_eq!(got.additions, expected.additions);
        assert_eq!(got.deletions, expected.deletions);
        assert_eq!(got.stats_complete, expected.stats_complete);
    }

    // Watermark equal to the newest checkpoint returns an empty list.
    let empty =
        list_turn_checkpoints_since_by_key(&path_of(&dir), 10, |_| Some(20_002_000)).unwrap();
    assert!(empty.entries.is_empty());
    assert_eq!(empty.total, 3);

    // Switching branches changes line.key; a newer watermark on `main` must not
    // hide an older unindexed checkpoint on `feature`.
    git_ok(root, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(root.join("feature.txt"), "branch\n").unwrap();
    rig.cfg.now_ms = 15_000_000;
    assert_eq!(take(&dir, &rig.cfg).outcome, CaptureOutcome::Captured);

    let mut watermarks = std::collections::HashMap::new();
    watermarks.insert(main_key, 20_002_000u64);

    let on_feature =
        list_turn_checkpoints_since_by_key(&path_of(&dir), 10, |key| watermarks.get(key).copied())
            .unwrap();
    assert_ne!(on_feature.key, all.key);
    assert_eq!(on_feature.entries.len(), 1);
    assert_eq!(on_feature.entries[0].id.parse::<u64>().unwrap(), 15_000_000);

    watermarks.insert(on_feature.key.clone(), 15_000_000);
    let on_feature_again =
        list_turn_checkpoints_since_by_key(&path_of(&dir), 10, |key| watermarks.get(key).copied())
            .unwrap();
    assert!(on_feature_again.entries.is_empty());
}

#[test]
fn policy_precedence_prefers_repo_override_and_applies_to_linked_worktrees() {
    let repo_a = init();
    let repo_b = init();
    let wt_parent = linked(&repo_a);
    let wt_a = wt_parent.path().join("wt");

    let common_a = resolve_git_common_dir(repo_a.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let common_b = resolve_git_common_dir(repo_b.path())
        .unwrap()
        .to_string_lossy()
        .into_owned();

    // Global off, repo_a explicitly enabled -> repo_a & its linked worktree are on; repo_b is off.
    let mut settings = crate::tool_config::TurnCheckpointSettings::default();
    settings.repos.insert(common_a.clone(), true);
    assert!(turn_checkpoint_enabled_for_cwd(repo_a.path(), &settings));
    assert!(turn_checkpoint_enabled_for_cwd(&wt_a, &settings));
    assert!(!turn_checkpoint_enabled_for_cwd(repo_b.path(), &settings));

    // Global on, repo_b explicitly disabled -> repo_b is off; repo_a is on.
    settings.enabled = true;
    settings.repos.insert(common_b, false);
    assert!(turn_checkpoint_enabled_for_cwd(repo_a.path(), &settings));
    assert!(!turn_checkpoint_enabled_for_cwd(repo_b.path(), &settings));

    // Non-repo directory falls back to global default.
    let nowhere = tempfile::TempDir::new().unwrap();
    assert!(turn_checkpoint_enabled_for_cwd(nowhere.path(), &settings));
    settings.enabled = false;
    assert!(!turn_checkpoint_enabled_for_cwd(nowhere.path(), &settings));
}

#[test]
fn restore_turn_checkpoint_files_restores_only_selected_paths_and_validates_boundaries() {
    let dir = init();
    let root = dir.path();
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/a.txt"), "a-v1\n").unwrap();
    std::fs::write(root.join("src/b.txt"), "b-v1\n").unwrap();
    git_ok(root, &["add", "src/a.txt", "src/b.txt"]);
    git_ok(root, &["commit", "-q", "-m", "v1"]);

    std::fs::write(root.join("src/a.txt"), "a-checkpoint\n").unwrap();
    std::fs::write(root.join("src/b.txt"), "b-checkpoint\n").unwrap();
    let rig = rig(5_000_000);
    let captured = capture_turn_checkpoint(
        root.to_str().unwrap(),
        &CaptureRequest {
            event: TurnEvent::TurnEnd,
            session_id: Some("sess-sel"),
            label: Some("checkpoint"),
        },
        &rig.cfg,
    );
    assert_eq!(captured.outcome, CaptureOutcome::Captured, "{captured:?}");
    let cp_ref = captured.ref_name.unwrap();

    std::fs::write(root.join("src/a.txt"), "a-broken\n").unwrap();
    std::fs::write(root.join("src/b.txt"), "b-good-keep\n").unwrap();
    std::fs::write(root.join("src/added_later.txt"), "extra\n").unwrap();

    // Reject path traversal, absolute paths, .git internals, backslashes, and empty lists.
    assert!(restore_turn_checkpoint_files(root, root, &cp_ref, &[], true).is_err());
    for bad in [
        "../outside.txt",
        "src/../../outside.txt",
        "/etc/passwd",
        ".git/config",
        ".GIT/HEAD",
        "src\\a.txt",
        "./src/a.txt",
        "",
    ] {
        let err = restore_turn_checkpoint_files(root, root, &cp_ref, &[bad.to_string()], true)
            .unwrap_err();
        assert!(!err.is_empty(), "expected rejection for {bad:?}");
    }

    // Reject symlink escaping repository root on Unix.
    #[cfg(unix)]
    {
        let outside = tempfile::TempDir::new().unwrap();
        let outside_file = outside.path().join("secret.txt");
        std::fs::write(&outside_file, "secret\n").unwrap();
        std::os::unix::fs::symlink(&outside_file, root.join("escape_link")).unwrap();
        let err =
            restore_turn_checkpoint_files(root, root, &cp_ref, &["escape_link".to_string()], true)
                .unwrap_err();
        assert!(err.contains("symlink"), "unexpected error: {err}");
        std::fs::remove_file(root.join("escape_link")).unwrap();
    }

    // Selective restore reverts only src/a.txt and removes src/added_later.txt, preserving src/b.txt.
    let restored = restore_turn_checkpoint_files(
        root,
        root,
        &cp_ref,
        &["src/a.txt".to_string(), "src/added_later.txt".to_string()],
        true,
    )
    .expect("selective restore succeeds");
    assert_eq!(
        restored.restored_paths,
        vec!["src/a.txt".to_string(), "src/added_later.txt".to_string()]
    );
    assert!(restored.op_snapshot_ref.starts_with("refs/gitpulse/ops/"));
    assert_eq!(
        std::fs::read_to_string(root.join("src/a.txt")).unwrap(),
        "a-checkpoint\n"
    );
    assert_eq!(
        std::fs::read_to_string(root.join("src/b.txt")).unwrap(),
        "b-good-keep\n"
    );
    assert!(!root.join("src/added_later.txt").exists());
}

#[test]
fn turn_end_triggers_catch_up_only_for_trusted_repos() {
    let dir = init();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let root_str = root.to_string_lossy().into_owned();
    crate::test_support::trust_repo(&root);

    let mut triggered = Vec::new();
    // TurnStart never triggers catch-up.
    assert!(!maybe_trigger_turn_end_catch_up_with(
        TurnEvent::TurnStart,
        &root_str,
        |path| {
            triggered.push(path.to_string());
            true
        }
    ));
    assert!(triggered.is_empty());

    // TurnEnd triggers catch-up for a trusted repo.
    assert!(maybe_trigger_turn_end_catch_up_with(
        TurnEvent::TurnEnd,
        &root_str,
        |path| {
            triggered.push(path.to_string());
            true
        }
    ));
    assert_eq!(triggered, vec![root_str.clone()]);

    // Untrusted repo never triggers catch-up even on TurnEnd.
    crate::test_support::name_a_program(&root);
    let _ = crate::repository_trust::revoke(&root_str);
    triggered.clear();
    assert!(!maybe_trigger_turn_end_catch_up_with(
        TurnEvent::TurnEnd,
        &root_str,
        |path| {
            triggered.push(path.to_string());
            true
        }
    ));
    assert!(triggered.is_empty());
}

#[test]
fn diff_turn_checkpoint_file_pairs_renames_and_redacts_secrets() {
    let dir = init();
    let tok = secret();
    let base_body = (0..30)
        .map(|i| format!("config line {i:02}\n"))
        .collect::<String>();
    std::fs::write(dir.path().join("old_cfg.txt"), &base_body).unwrap();
    git_ok(dir.path(), &["add", "old_cfg.txt"]);
    git_ok(dir.path(), &["commit", "-q", "-m", "add cfg"]);

    // Rename old_cfg.txt -> new_cfg.txt (staged so tracked capture admits it)
    // and embed a secret-like token in both the renamed file and tracked.txt.
    std::fs::remove_file(dir.path().join("old_cfg.txt")).unwrap();
    std::fs::write(
        dir.path().join("new_cfg.txt"),
        format!("{base_body}TOKEN={tok}\n"),
    )
    .unwrap();
    git_ok(dir.path(), &["add", "new_cfg.txt"]);
    std::fs::write(dir.path().join("tracked.txt"), format!("base\nAPI={tok}\n")).unwrap();

    let r = rig(5_100_000);
    let captured = take(&dir, &r.cfg);
    assert_eq!(captured.outcome, CaptureOutcome::Captured, "{captured:?}");
    let id = captured.id.unwrap();

    // Even without passing old_path, rename pairing detects old_cfg.txt -> new_cfg.txt.
    let renamed_diff =
        diff_turn_checkpoint_file(&path_of(&dir), &id, None, "new_cfg.txt", None).unwrap();
    assert!(
        renamed_diff.patch.contains("rename from old_cfg.txt")
            && renamed_diff.patch.contains("rename to new_cfg.txt"),
        "expected paired rename patch, got:\n{}",
        renamed_diff.patch
    );
    assert!(renamed_diff.redacted, "expected secret redaction flag");
    assert!(
        !renamed_diff.patch.contains(&tok),
        "raw secret leaked in renamed file diff"
    );

    // Tracked modified file is also redacted.
    let tracked_diff =
        diff_turn_checkpoint_file(&path_of(&dir), &id, None, "tracked.txt", None).unwrap();
    assert!(tracked_diff.redacted);
    assert!(!tracked_diff.patch.contains(&tok));
}
