//! Integration tests for the unified `v2` multi-tree worktree snapshot engine
//! shared by turn checkpoints (`refs/gitpulse/turns/*`) and agent operation
//! snapshots (`refs/gitpulse/ops/*`).

use waylode_lib::procguard::LockedSpawn;
mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use waylode_lib::engine::git_writer::{GitWriter, OpUndoExpectation, OP_REF_PREFIX};
use waylode_lib::engine::turn_checkpoint::{
    capture_turn_checkpoint, restore_turn_checkpoint, CaptureConfig, CaptureOutcome,
    CaptureRequest, TurnEvent,
};
use waylode_lib::engine::worktree_snapshot::preview_worktree_snapshot;

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> std::io::Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "gitpulse-worktree-snapshot-it-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
            n
        ));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn git(dir: &Path, args: &[&str]) -> std::process::Output {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .output_locked()
        .expect("git must be on PATH")
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let out = git(dir, args);
    assert!(
        out.status.success(),
        "git {args:?} failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct TestRepo {
    dir: TempDir,
}

impl TestRepo {
    fn init() -> Self {
        let dir = TempDir::new().expect("tempdir");
        git_ok(dir.path(), &["init", "-b", "main"]);
        common::trust_repo(dir.path());
        git_ok(dir.path(), &["config", "user.email", "test@example.com"]);
        git_ok(dir.path(), &["config", "user.name", "Test User"]);
        git_ok(dir.path(), &["config", "commit.gpgsign", "false"]);
        let repo = Self { dir };
        repo.write_file("README.md", "initial\n");
        repo.write_file("staged.txt", "base staged\n");
        repo.write_file("unstaged.txt", "base unstaged\n");
        repo.write_file("partial.txt", "base partial\n");
        git_ok(repo.dir.path(), &["add", "."]);
        git_ok(repo.dir.path(), &["commit", "-m", "initial commit"]);
        repo
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn path_str(&self) -> String {
        self.dir.path().to_string_lossy().into_owned()
    }

    fn write_file(&self, rel: &str, contents: &str) {
        let full = self.dir.path().join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent dirs");
        }
        fs::write(&full, contents).expect("write file");
    }

    fn read_file(&self, rel: &str) -> String {
        fs::read_to_string(self.dir.path().join(rel)).expect("read file")
    }
}

/// AC #1: Capture a `v2` checkpoint with staged edits, unstaged edits,
/// partially staged edits, admitted untracked files, and an omitted `.env.local`
/// file; mutate/wipe the worktree and add a post-checkpoint untracked file;
/// restore the checkpoint and assert exact staged vs. unstaged boundaries and
/// untracked file preservation.
#[test]
fn v2_turn_checkpoint_preserves_staged_unstaged_and_untracked_boundaries() {
    let repo = TestRepo::init();

    // 1. Staged-only edit
    repo.write_file("staged.txt", "staged v2\n");
    git_ok(repo.path(), &["add", "staged.txt"]);

    // 2. Unstaged-only edit
    repo.write_file("unstaged.txt", "unstaged v2\n");

    // 3. Partially staged file (index != HEAD and worktree != index)
    repo.write_file("partial.txt", "partial staged layer\n");
    git_ok(repo.path(), &["add", "partial.txt"]);
    repo.write_file("partial.txt", "partial worktree layer\n");

    // 4. Admitted untracked file + omitted `.env.local` file
    repo.write_file("notes/todo.txt", "remember me\n");
    repo.write_file(".env.local", "SECRET_KEY=do_not_capture\n");

    let capture = capture_turn_checkpoint(
        &repo.path_str(),
        &CaptureRequest {
            event: TurnEvent::TurnEnd,
            session_id: Some("sess-v2"),
            label: Some("v2 boundary checkpoint"),
        },
        &CaptureConfig::production(),
    );
    assert_eq!(capture.outcome, CaptureOutcome::Captured, "{capture:?}");
    let checkpoint_ref = capture.ref_name.expect("checkpoint ref");
    assert_eq!(capture.omissions.untracked_admitted, 1);
    assert_eq!(capture.omissions.env_files, 1);

    // Mutate everything away and introduce a post-checkpoint untracked file.
    git_ok(repo.path(), &["reset", "--hard", "HEAD"]);
    fs::remove_file(repo.path().join("notes/todo.txt")).expect("remove admitted untracked");
    repo.write_file("stray_after.txt", "should be quarantined\n");
    // `.env.local` remains untouched on disk.
    assert!(repo.path().join(".env.local").exists());

    let restored = restore_turn_checkpoint(repo.path(), repo.path(), &checkpoint_ref, true)
        .expect("restore v2 checkpoint");
    assert_eq!(restored.version, 2);
    assert_eq!(restored.omissions.env_files, 1);

    // Verify exact staged index contents (`git show :path`).
    assert_eq!(git_ok(repo.path(), &["show", ":staged.txt"]), "staged v2");
    assert_eq!(
        git_ok(repo.path(), &["show", ":unstaged.txt"]),
        "base unstaged"
    );
    assert_eq!(
        git_ok(repo.path(), &["show", ":partial.txt"]),
        "partial staged layer"
    );

    // Verify exact working-tree contents.
    assert_eq!(repo.read_file("staged.txt"), "staged v2\n");
    assert_eq!(repo.read_file("unstaged.txt"), "unstaged v2\n");
    assert_eq!(repo.read_file("partial.txt"), "partial worktree layer\n");

    // Verify staged vs. unstaged diff boundaries.
    let cached_out = git_ok(repo.path(), &["diff", "--cached", "--name-only"]);
    let cached_names: Vec<&str> = cached_out.lines().map(str::trim).collect();
    assert!(cached_names.contains(&"staged.txt"), "{cached_names:?}");
    assert!(cached_names.contains(&"partial.txt"), "{cached_names:?}");
    assert!(!cached_names.contains(&"unstaged.txt"), "{cached_names:?}");

    let unstaged_out = git_ok(repo.path(), &["diff", "--name-only"]);
    let unstaged_names: Vec<&str> = unstaged_out.lines().map(str::trim).collect();
    assert!(
        unstaged_names.contains(&"unstaged.txt"),
        "{unstaged_names:?}"
    );
    assert!(
        unstaged_names.contains(&"partial.txt"),
        "{unstaged_names:?}"
    );
    assert!(
        !unstaged_names.contains(&"staged.txt"),
        "{unstaged_names:?}"
    );

    // Verify untracked files: admitted file restored, stray post-checkpoint file removed, `.env.local` untouched.
    assert_eq!(repo.read_file("notes/todo.txt"), "remember me\n");
    assert!(
        !repo.path().join("stray_after.txt").exists(),
        "post-checkpoint untracked file must be removed"
    );
    assert_eq!(
        repo.read_file(".env.local"),
        "SECRET_KEY=do_not_capture\n",
        "omitted .env.local must remain untouched on disk"
    );
}

/// AC #2: Restore a checkpoint on a clean worktree, then run
/// `undo_op_snapshot_with_gate` on the pre-restore op snapshot and verify exact
/// worktree, index, and untracked restoration with zero leftover files.
#[test]
fn undo_op_snapshot_after_checkpoint_restore_leaves_zero_leftovers() {
    let repo = TestRepo::init();

    // Capture a checkpoint that contains tracked + staged + untracked changes.
    repo.write_file("staged.txt", "checkpoint staged\n");
    git_ok(repo.path(), &["add", "staged.txt"]);
    repo.write_file("unstaged.txt", "checkpoint unstaged\n");
    repo.write_file("fresh_untracked.txt", "from checkpoint\n");

    let capture = capture_turn_checkpoint(
        &repo.path_str(),
        &CaptureRequest {
            event: TurnEvent::TurnEnd,
            session_id: Some("sess-clean-undo"),
            label: Some("dirty checkpoint"),
        },
        &CaptureConfig::production(),
    );
    assert_eq!(capture.outcome, CaptureOutcome::Captured, "{capture:?}");
    let checkpoint_ref = capture.ref_name.expect("checkpoint ref");

    // Return to a completely clean worktree.
    git_ok(repo.path(), &["reset", "--hard", "HEAD"]);
    fs::remove_file(repo.path().join("fresh_untracked.txt")).expect("remove untracked");
    assert_eq!(git_ok(repo.path(), &["status", "--porcelain"]), "");

    // Restore the checkpoint onto the clean worktree. This records a pre-restore
    // v2 op snapshot of the clean worktree before applying the checkpoint.
    let restored = restore_turn_checkpoint(repo.path(), repo.path(), &checkpoint_ref, false)
        .expect("restore onto clean worktree");
    assert!(repo.path().join("fresh_untracked.txt").exists());
    assert_eq!(repo.read_file("unstaged.txt"), "checkpoint unstaged\n");

    // Undo the pre-restore op snapshot.
    let mut plan =
        GitWriter::prepare_op_undo(&repo.path_str(), restored.op_snapshot_seq).expect("plan");
    plan.confirm_dirty = true;
    let outcome = GitWriter::undo_op_snapshot_with_gate(&repo.path_str(), &plan, &mut |_| Ok(()))
        .expect("undo op snapshot");

    assert!(outcome.worktree_restored);
    assert!(
        outcome.safety_snapshot_ref.is_some(),
        "pre-undo safety snapshot must be recorded"
    );

    // Worktree, index, and untracked files must be completely clean with zero leftovers.
    assert_eq!(
        git_ok(repo.path(), &["status", "--porcelain"]),
        "",
        "expected clean worktree after undoing checkpoint restore"
    );
    assert!(
        !repo.path().join("fresh_untracked.txt").exists(),
        "leftover untracked file must not remain after undo"
    );
    assert_eq!(repo.read_file("staged.txt"), "base staged\n");
    assert_eq!(repo.read_file("unstaged.txt"), "base unstaged\n");
}

/// AC #3: Confirm legacy `v1` turn checkpoints and legacy `v1` op snapshots
/// still restore and undo cleanly through the compatibility path.
#[test]
fn legacy_v1_checkpoint_and_op_snapshot_still_restore_and_undo_cleanly() {
    let repo = TestRepo::init();
    let head_oid = git_ok(repo.path(), &["rev-parse", "HEAD"]);

    // --- Part A: Legacy v1 turn checkpoint (single tree, no v2 trailers) ---
    repo.write_file("unstaged.txt", "legacy v1 worktree\n");
    git_ok(repo.path(), &["add", "unstaged.txt"]);
    let v1_tree = git_ok(repo.path(), &["write-tree"]);
    git_ok(repo.path(), &["reset", "--hard", "HEAD"]);

    let v1_msg = "GitPulse turn checkpoint\n\nGitPulse-Turn-Event: stop\nGitPulse-Turn-Label: legacy v1\nGitPulse-Turn-Omissions: found=0 admitted=0 env=0 flagged=0 unreadable=0 toolarge=0 nested=0 state=0 wholesale=- cap_files=2000 cap_bytes=52428800 found_bytes=0\n";
    let v1_commit = git_ok(
        repo.path(),
        &["commit-tree", &v1_tree, "-p", &head_oid, "-m", v1_msg],
    );
    let v1_ref = "refs/gitpulse/turns/legacy-test/000001";
    git_ok(repo.path(), &["update-ref", v1_ref, &v1_commit]);

    let restored = restore_turn_checkpoint(repo.path(), repo.path(), v1_ref, true)
        .expect("restore legacy v1 checkpoint");
    assert_eq!(restored.version, 1);
    assert_eq!(repo.read_file("unstaged.txt"), "legacy v1 worktree\n");
    // Legacy v1 restore keeps index reset to HEAD (tracked diffs appear unstaged).
    assert_eq!(
        git_ok(repo.path(), &["show", ":unstaged.txt"]),
        "base unstaged"
    );

    // --- Part B: Legacy v1 op snapshot (JSON with v=1 and stash_oid) ---
    git_ok(repo.path(), &["reset", "--hard", "HEAD"]);
    repo.write_file("unstaged.txt", "legacy v1 stash content\n");
    let stash_oid = git_ok(repo.path(), &["stash", "create", "legacy v1 op"]);
    assert!(!stash_oid.is_empty(), "stash create must produce an oid");

    // Advance HEAD so undo has both a ref move and a stash apply to perform.
    git_ok(repo.path(), &["reset", "--hard", "HEAD"]);
    repo.write_file("README.md", "post-op commit\n");
    git_ok(repo.path(), &["add", "README.md"]);
    git_ok(repo.path(), &["commit", "-m", "post-op"]);
    let empty_tree = git_ok(repo.path(), &["hash-object", "-t", "tree", "/dev/null"]);

    let payload = format!(
        r#"{{"v":1,"seq":77,"created_at":1700000000,"command":"legacy_op","head_ref":"refs/heads/main","head_oid":"{head_oid}","stash_oid":"{stash_oid}","refs":[{{"refname":"refs/heads/main","oid":"{head_oid}"}}]}}"#
    );
    let v1_op_commit = git_ok(
        repo.path(),
        &["commit-tree", &empty_tree, "-p", &stash_oid, "-m", &payload],
    );
    let v1_op_ref = format!("{OP_REF_PREFIX}77");
    git_ok(repo.path(), &["update-ref", &v1_op_ref, &v1_op_commit]);

    let preview = preview_worktree_snapshot(&repo.path_str(), None, &v1_op_ref)
        .expect("preview legacy v1 op snapshot");
    assert_eq!(preview.version, 1);

    let mut plan = GitWriter::prepare_op_undo(&repo.path_str(), 77).expect("prepare v1 undo");
    plan.confirm_dirty = true;
    let outcome = GitWriter::undo_op_snapshot_with_gate(&repo.path_str(), &plan, &mut |_| Ok(()))
        .expect("undo legacy v1 op snapshot");

    assert_eq!(outcome.head_after.as_deref(), Some(head_oid.as_str()));
    assert!(outcome.worktree_restored);
    assert_eq!(repo.read_file("unstaged.txt"), "legacy v1 stash content\n");
}

/// AC #4: Verify `preview_worktree_snapshot` reports `created_refs` deletions
/// and `Omissions` warnings, and `undo_op_snapshot_with_gate` rejects stale or
/// concurrently created `created_refs`.
#[test]
fn preview_reports_deletions_and_omissions_and_cas_rejects_stale_created_refs() {
    let repo = TestRepo::init();

    // Put an omitted `.env.local` file in the worktree before recording the op snapshot.
    repo.write_file(".env.local", "API_TOKEN=secret\n");
    let seq = GitWriter::record_op_snapshot_with_limits(
        &repo.path_str(),
        "agent_branch_and_tag",
        Some("sess-cas"),
        None,
        1_700_000_200_000,
        50,
        2_000,
    )
    .expect("record op snapshot")
    .seq;
    let op_ref = format!("{OP_REF_PREFIX}{seq}");

    // Create post-snapshot branch and tag (`created_refs`).
    git_ok(repo.path(), &["branch", "agent/tmp-branch"]);
    git_ok(repo.path(), &["tag", "v0.0.1-temp"]);

    let preview =
        preview_worktree_snapshot(&repo.path_str(), None, &op_ref).expect("preview op snapshot");
    assert_eq!(preview.version, 2);
    assert!(preview.omissions.is_partial());
    assert_eq!(preview.omissions.env_files, 1);
    assert!(
        preview.omitted_samples.iter().any(|s| s == ".env.local"),
        "expected .env.local in omitted_samples: {:?}",
        preview.omitted_samples
    );

    let delete_names: Vec<&str> = preview
        .refs_to_delete
        .iter()
        .map(|r| r.refname.as_str())
        .collect();
    assert!(
        delete_names.contains(&"refs/heads/agent/tmp-branch"),
        "{delete_names:?}"
    );
    assert!(
        delete_names.contains(&"refs/tags/v0.0.1-temp"),
        "{delete_names:?}"
    );

    // Prepare the undo plan before concurrent mutations.
    let stale_plan = GitWriter::prepare_op_undo(&repo.path_str(), seq).expect("prepare plan");
    assert_eq!(stale_plan.expected_created_refs.len(), 2);

    // Case 1: Concurrent creation of another ref after `prepare_op_undo` must be rejected.
    git_ok(repo.path(), &["branch", "agent/concurrent-branch"]);
    let err_concurrent =
        GitWriter::undo_op_snapshot_with_gate(&repo.path_str(), &stale_plan, &mut |_| Ok(()))
            .expect_err("must reject concurrently created ref not in expected_created_refs");
    assert!(
        err_concurrent.message().contains("agent/concurrent-branch")
            || err_concurrent.message().contains("created after"),
        "unexpected error: {}",
        err_concurrent.message()
    );

    // Case 2: Mutating an expected created_ref OID must also be rejected.
    let mut moved_plan = GitWriter::prepare_op_undo(&repo.path_str(), seq).expect("prepare plan 2");
    moved_plan.expected_created_refs = moved_plan
        .expected_created_refs
        .into_iter()
        .map(|mut e| {
            if e.refname == "refs/heads/agent/tmp-branch" {
                e = OpUndoExpectation {
                    refname: e.refname,
                    expected_oid: Some("0000000000000000000000000000000000000000".to_string()),
                };
            }
            e
        })
        .collect();
    let err_stale =
        GitWriter::undo_op_snapshot_with_gate(&repo.path_str(), &moved_plan, &mut |_| Ok(()))
            .expect_err("must reject stale expected_created_refs OID");
    assert!(
        err_stale.message().contains("agent/tmp-branch") || err_stale.message().contains("moved"),
        "unexpected error: {}",
        err_stale.message()
    );

    // Case 3: Fresh plan succeeds and deletes all 3 post-snapshot refs.
    let mut fresh_plan = GitWriter::prepare_op_undo(&repo.path_str(), seq).expect("fresh plan");
    assert_eq!(fresh_plan.expected_created_refs.len(), 3);
    fresh_plan.confirm_dirty = true;
    let outcome =
        GitWriter::undo_op_snapshot_with_gate(&repo.path_str(), &fresh_plan, &mut |_| Ok(()))
            .expect("fresh undo succeeds");
    assert_eq!(outcome.deleted_refs, 3);
    assert!(
        git(
            repo.path(),
            &["show-ref", "--verify", "refs/heads/agent/tmp-branch"]
        )
        .status
        .code()
            != Some(0)
    );
    assert!(
        git(
            repo.path(),
            &["show-ref", "--verify", "refs/tags/v0.0.1-temp"]
        )
        .status
        .code()
            != Some(0)
    );
}
