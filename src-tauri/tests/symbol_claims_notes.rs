//! End-to-end plain-Git integration tests for `refs/notes/waylode-claims`:
//! - Cross-repo SHA-256 hash vector parity with DevCouncil PR Gate
//! - Remote note publication and cross-branch symbol collision detection (exit 1)
//! - Concurrent pushes to `refs/notes/waylode-claims` recovered via `cat_sort_uniq` merge + retry
//! - Offline resilience when remote is unreachable (exit 3)
//! - Pruning stale notes for merged/deleted branches

use std::fs;
use std::path::Path;

use tempfile::TempDir;
use waylode_lib::engine::git_cli::{git_global, git_text};
use waylode_lib::engine::symbol_claims::{
    build_current_branch_claim, evaluate_collisions, fetch_claim_notes, hash_symbol_key,
    parse_claim_note, prune_stale_claim_notes, publish_branch_claim, FailOnLevel, CLAIMS_NOTES_REF,
    DEFAULT_PUSH_RETRIES, EXIT_INCOMPLETE,
};

fn init_bare_remote(path: &Path) {
    let p = path.to_string_lossy().into_owned();
    git_global(&["init", "--bare", "-b", "main", &p]).expect("init bare remote");
}

fn clone_repo(remote: &Path, dst: &Path) {
    let r = remote.to_string_lossy().into_owned();
    let d = dst.to_string_lossy().into_owned();
    git_global(&["clone", &r, &d]).expect("clone repo");
    git_text(dst, &["config", "user.name", "Claims Tester"]).expect("set user.name");
    git_text(dst, &["config", "user.email", "claims-tester@example.com"]).expect("set user.email");
}

fn commit_file(repo: &Path, rel: &str, content: &str, msg: &str) -> String {
    let full = repo.join(rel);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).expect("create parent dirs");
    }
    fs::write(&full, content).expect("write file");
    git_text(repo, &["add", rel]).expect("git add");
    git_text(repo, &["commit", "-m", msg]).expect("git commit");
    git_text(repo, &["rev-parse", "HEAD"])
        .expect("rev-parse HEAD")
        .trim()
        .to_string()
}

#[test]
fn cross_repo_hash_vector_and_privacy() {
    let h = hash_symbol_key("", "src/lib.rs", "pkg::compute");
    assert_eq!(
        h,
        "sha256:f3e8937277a7230bc1dd1747afd4d529b4b99399b410ea317c65fc219d97d252"
    );
    assert!(!h.contains("compute"));
}

#[test]
fn symbol_claims_publish_collide_merge_offline_and_prune() {
    let tmp = TempDir::new().expect("tempdir");
    let bare = tmp.path().join("origin.git");
    let seed = tmp.path().join("seed");
    let dev_a = tmp.path().join("dev_a");
    let dev_b = tmp.path().join("dev_b");

    init_bare_remote(&bare);
    fs::create_dir_all(&seed).expect("mkdir seed");
    let seed_str = seed.to_string_lossy().into_owned();
    git_global(&["init", "-b", "main", &seed_str]).expect("init seed");
    git_text(&seed, &["config", "user.name", "Claims Tester"]).expect("user.name");
    git_text(
        &seed,
        &["config", "user.email", "claims-tester@example.com"],
    )
    .expect("user.email");
    commit_file(
        &seed,
        "src/calc.rs",
        "pub fn compute_total(x: i32) -> i32 {\n    x + 1\n}\n\npub fn helper_other(y: i32) -> i32 {\n    y * 2\n}\n",
        "initial commit",
    );
    let bare_str = bare.to_string_lossy().into_owned();
    git_text(&seed, &["remote", "add", "origin", &bare_str]).expect("add remote");
    git_text(&seed, &["push", "-u", "origin", "main"]).expect("push main");

    // Two independent clones simulating two developers on different machines.
    clone_repo(&bare, &dev_a);
    clone_repo(&bare, &dev_b);

    // Developer A modifies `compute_total`, pushes branch, and publishes claim note.
    git_text(&dev_a, &["checkout", "-b", "feat/dev-a"]).expect("checkout feat/dev-a");
    let sha_a = commit_file(
        &dev_a,
        "src/calc.rs",
        "pub fn compute_total(x: i32) -> i32 {\n    x + 10\n}\n\npub fn helper_other(y: i32) -> i32 {\n    y * 2\n}\n",
        "dev A edits compute_total",
    );
    git_text(&dev_a, &["push", "-u", "origin", "feat/dev-a"]).expect("push feat/dev-a");
    let claim_a = build_current_branch_claim(&dev_a, Some("origin/main"), "").expect("claim A");
    assert!(
        !claim_a.symbol_hashes.is_empty(),
        "expected symbol hashes from diff hunk"
    );
    let pub_a = publish_branch_claim(&dev_a, "origin", &claim_a, true, DEFAULT_PUSH_RETRIES);
    assert!(pub_a.ok && pub_a.pushed, "publish A failed: {pub_a:?}");

    // Developer B also modifies `compute_total` on a separate branch.
    git_text(&dev_b, &["fetch", "origin"]).expect("fetch origin in dev_b");
    git_text(&dev_b, &["checkout", "-b", "feat/dev-b"]).expect("checkout feat/dev-b");
    let _sha_b = commit_file(
        &dev_b,
        "src/calc.rs",
        "pub fn compute_total(x: i32) -> i32 {\n    x + 99\n}\n\npub fn helper_other(y: i32) -> i32 {\n    y * 2\n}\n",
        "dev B edits compute_total",
    );

    // `evaluate_collisions` on dev_b with `--fail-on symbol` must detect collision and exit 1.
    let dev_b_str = dev_b.to_string_lossy().into_owned();
    let (report, exit_code) =
        evaluate_collisions(&dev_b_str, FailOnLevel::Symbol, "origin", true, "")
            .expect("evaluate_collisions");
    assert_eq!(
        exit_code, 1,
        "expected exit 1 on symbol collision: {report:?}"
    );
    assert!(report.failed);
    assert_eq!(report.remote_collisions.len(), 1);
    assert!(!report.remote_collisions[0]
        .overlapping_symbol_hashes
        .is_empty());

    // Privacy check: raw symbol name must not appear in serialized claim note.
    let raw_note = git_text(
        &dev_b,
        &["notes", "--ref", CLAIMS_NOTES_REF, "show", &sha_a],
    )
    .expect("show note A");
    assert!(!raw_note.contains("compute_total"));
    let parsed_note = parse_claim_note(&raw_note).expect("parse note A");
    assert_eq!(parsed_note.len(), 1);

    // Concurrent notes push test: dev_b edits a disjoint symbol and publishes without fetching first,
    // after dev_a pushes another note. Bounded retry + cat_sort_uniq must recover cleanly.
    git_text(
        &dev_b,
        &["checkout", "-b", "feat/dev-b-clean", "origin/main"],
    )
    .expect("checkout clean branch");
    let sha_b_clean = commit_file(
        &dev_b,
        "src/extra.rs",
        "pub fn disjoint_symbol() -> bool {\n    true\n}\n",
        "dev B disjoint symbol",
    );
    git_text(&dev_b, &["push", "-u", "origin", "feat/dev-b-clean"]).expect("push feat/dev-b-clean");

    // Create a second commit/note on dev_a and push it so dev_b's local notes ref is stale.
    git_text(&dev_a, &["checkout", "-b", "feat/dev-a-2", "origin/main"]).expect("checkout a-2");
    let sha_a2 = commit_file(
        &dev_a,
        "src/other.rs",
        "pub fn another_symbol() -> usize {\n    7\n}\n",
        "dev A second branch",
    );
    git_text(&dev_a, &["push", "-u", "origin", "feat/dev-a-2"]).expect("push feat/dev-a-2");
    let claim_a2 = build_current_branch_claim(&dev_a, Some("origin/main"), "").expect("claim A2");
    let pub_a2 = publish_branch_claim(&dev_a, "origin", &claim_a2, true, DEFAULT_PUSH_RETRIES);
    assert!(pub_a2.ok && pub_a2.pushed, "publish A2 failed: {pub_a2:?}");

    // Now dev_b publishes without fetching first -> hits non-fast-forward, merges with cat_sort_uniq, retries, succeeds!
    let claim_b_clean =
        build_current_branch_claim(&dev_b, Some("origin/main"), "").expect("claim B clean");
    let pub_b = publish_branch_claim(&dev_b, "origin", &claim_b_clean, true, DEFAULT_PUSH_RETRIES);
    assert!(
        pub_b.ok && pub_b.pushed,
        "concurrent publish B failed: {pub_b:?}"
    );
    assert!(
        pub_b.retries >= 1,
        "expected at least 1 retry on non-ff push"
    );

    // Verify all notes survived the merge on dev_b.
    assert!(fetch_claim_notes(&dev_b, "origin").expect("fetch after merge"));
    assert!(git_text(
        &dev_b,
        &["notes", "--ref", CLAIMS_NOTES_REF, "show", &sha_a]
    )
    .is_ok());
    assert!(git_text(
        &dev_b,
        &["notes", "--ref", CLAIMS_NOTES_REF, "show", &sha_a2]
    )
    .is_ok());
    assert!(git_text(
        &dev_b,
        &["notes", "--ref", CLAIMS_NOTES_REF, "show", &sha_b_clean]
    )
    .is_ok());

    // Offline resilience test: point a remote at an unreachable path and verify exit 3.
    git_text(
        &dev_b,
        &[
            "remote",
            "add",
            "offline-remote",
            "/nonexistent/unreachable/remote.git",
        ],
    )
    .expect("add offline remote");
    let (offline_report, offline_code) =
        evaluate_collisions(&dev_b_str, FailOnLevel::Symbol, "offline-remote", true, "")
            .expect("offline evaluate_collisions");
    assert_eq!(
        offline_code, EXIT_INCOMPLETE,
        "expected exit 3 offline: {offline_report:?}"
    );
    assert!(offline_report.incomplete_remote_sync);

    // Pruning test: delete feat/dev-a-2 on remote + local and prune stale notes.
    git_text(&dev_a, &["push", "origin", "--delete", "feat/dev-a-2"])
        .expect("delete remote branch");
    git_text(&dev_b, &["fetch", "--prune", "origin"]).expect("fetch --prune");
    let prune = prune_stale_claim_notes(&dev_b, "origin", true, DEFAULT_PUSH_RETRIES);
    assert!(prune.ok, "prune failed: {prune:?}");
    assert!(
        prune.pruned_commits.contains(&sha_a2),
        "expected deleted branch commit {sha_a2} to be pruned: {prune:?}"
    );
    assert!(
        git_text(
            &dev_b,
            &["notes", "--ref", CLAIMS_NOTES_REF, "show", &sha_a2]
        )
        .is_err(),
        "pruned note should no longer exist"
    );
    assert!(
        git_text(
            &dev_b,
            &["notes", "--ref", CLAIMS_NOTES_REF, "show", &sha_b_clean]
        )
        .is_ok(),
        "active branch note should remain"
    );
}
