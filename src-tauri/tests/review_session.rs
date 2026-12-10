use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Duration;
use waylode_lib::diff::review_session::{
    clear_review_session_in, load_review_session_in, prune_review_bundles_in,
    save_review_session_in, write_review_bundle_in, PersistedReviewComment,
};

static NEXT_DIR: AtomicU64 = AtomicU64::new(1);

fn temp_dir(name: &str) -> PathBuf {
    let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "waylode-review-it-{name}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

fn sample_comment(id: &str, scope: &str, file: &str, note: &str) -> PersistedReviewComment {
    PersistedReviewComment {
        id: id.into(),
        scope_key: scope.into(),
        file_path: file.into(),
        start_line: 40,
        end_line: 46,
        side: "new".into(),
        snippet: "+ return ok;".into(),
        note: note.into(),
        created_at: 1_700_000_000_000,
    }
}

#[test]
fn persists_reloads_and_clears_repo_scoped_review_sessions() {
    let dir = temp_dir("sessions");
    let repo = "/tmp/waylode-sample-repo";
    let diff_scope = "diff:/tmp/waylode-sample-repo\0\0";
    let pr_scope = "pr:/tmp/waylode-sample-repo:17:abc123";

    assert!(load_review_session_in(&dir, repo)
        .expect("load empty")
        .is_empty());

    let c1 = sample_comment("c1", diff_scope, "src/lib/a.ts", "Refactor range");
    let c2 = sample_comment("c2", pr_scope, "src/lib/b.ts", "Handle edge case");

    save_review_session_in(&dir, repo, diff_scope, vec![c1.clone()]).expect("save diff scope");
    save_review_session_in(&dir, repo, pr_scope, vec![c2.clone()]).expect("save pr scope");

    let loaded = load_review_session_in(&dir, repo).expect("reload persisted session");
    assert_eq!(loaded.len(), 2);
    assert_eq!(loaded.get(diff_scope), Some(&vec![c1]));
    assert_eq!(loaded.get(pr_scope), Some(&vec![c2.clone()]));

    clear_review_session_in(&dir, repo, Some(diff_scope)).expect("clear diff scope");
    let remaining = load_review_session_in(&dir, repo).expect("reload after single-scope clear");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining.get(pr_scope), Some(&vec![c2]));

    clear_review_session_in(&dir, repo, None).expect("clear entire repo session");
    assert!(load_review_session_in(&dir, repo)
        .expect("reload after full clear")
        .is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn writes_markdown_bundles_and_prunes_stale_files() {
    let dir = temp_dir("bundles");
    let repo = "/tmp/waylode-sample-repo";

    let p1 = write_review_bundle_in(&dir, repo, "# Bundle 1\nNotes", Some("worktree diff"))
        .expect("write bundle 1");
    thread::sleep(Duration::from_millis(15));
    let p2 = write_review_bundle_in(&dir, repo, "# Bundle 2\nNotes", Some("pr-42"))
        .expect("write bundle 2");
    thread::sleep(Duration::from_millis(15));
    let p3 = write_review_bundle_in(&dir, repo, "# Bundle 3\nNotes", None).expect("write bundle 3");

    assert!(Path::new(&p1).exists());
    assert!(Path::new(&p2).exists());
    assert!(Path::new(&p3).exists());
    assert_eq!(
        fs::read_to_string(&p2).expect("read bundle 2"),
        "# Bundle 2\nNotes"
    );

    let pruned_excess = prune_review_bundles_in(&dir, Duration::from_secs(3600), 2);
    assert_eq!(pruned_excess, 1);
    assert!(!Path::new(&p1).exists());
    assert!(Path::new(&p2).exists());
    assert!(Path::new(&p3).exists());

    thread::sleep(Duration::from_millis(15));
    let pruned_age = prune_review_bundles_in(&dir, Duration::from_millis(1), 10);
    assert_eq!(pruned_age, 2);
    assert!(!Path::new(&p2).exists());
    assert!(!Path::new(&p3).exists());

    let _ = fs::remove_dir_all(&dir);
}
