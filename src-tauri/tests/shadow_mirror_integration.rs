//! Integration tests for the isolated shadow bare mirror and multi-signal
//! patch-ID clustering engine (`engine::shadow_mirror`).

use waylode_lib::procguard::LockedSpawn;
mod common;

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;
use waylode_lib::engine::shadow_mirror::{
    export_shadow_mirror_dedup_plan_in_cache, query_shadow_mirror_clusters_in_cache,
    sync_shadow_mirror_in_cache, ClusterTier, ShadowMirrorSyncOptions,
};
use waylode_lib::graph::{self, RefScope};
use waylode_lib::repository_trust;

fn git(dir: &Path, args: &[&str]) -> std::process::Output {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Waylode Test")
        .env("GIT_AUTHOR_EMAIL", "test@waylode.local")
        .env("GIT_COMMITTER_NAME", "Waylode Test")
        .env("GIT_COMMITTER_EMAIL", "test@waylode.local")
        .output_locked()
        .expect("git must be on PATH")
}

fn git_ok(dir: &Path, args: &[&str]) -> String {
    let out = git(dir, args);
    assert!(
        out.status.success(),
        "git {args:?} in {} failed:\nstdout: {}\nstderr: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn git_stdin_ok(dir: &Path, args: &[&str], stdin_data: &str) {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let mut child = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_locked()
        .expect("spawn git");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin_data.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn grant_trust(repo: &Path) {
    let preview = repository_trust::inspect(&repo.to_string_lossy()).expect("inspect repo");
    repository_trust::grant(&preview.path, &preview.identity, false).expect("grant trust");
}

/// Captures a recursive snapshot of `(relative_path -> byte_len)` for a `.git`
/// directory to prove the primary repository gains zero refs and zero objects.
fn snapshot_git_dir(git_dir: &Path) -> BTreeMap<String, u64> {
    fn walk(root: &Path, cur: &Path, out: &mut BTreeMap<String, u64>) {
        for entry in fs::read_dir(cur).expect("read_dir") {
            let entry = entry.expect("dir entry");
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).expect("metadata");
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if meta.is_dir() {
                walk(root, &path, out);
            } else {
                out.insert(rel, meta.len());
            }
        }
    }
    let mut map = BTreeMap::new();
    walk(git_dir, git_dir, &mut map);
    map
}

struct Fixture {
    _root: TempDir,
    remote_dir: PathBuf,
    primary_dir: PathBuf,
    cache_dir: PathBuf,
}

fn create_fixture(trust: bool) -> Fixture {
    let root = TempDir::new().expect("tempdir");
    let remote_dir = root.path().join("remote.git");
    let work_dir = root.path().join("seed");
    let primary_dir = root.path().join("primary");
    let cache_dir = root.path().join("cache");
    fs::create_dir_all(&remote_dir).unwrap();
    fs::create_dir_all(&work_dir).unwrap();
    fs::create_dir_all(&cache_dir).unwrap();

    git_ok(&remote_dir, &["init", "--bare", "--initial-branch=main"]);
    git_ok(&work_dir, &["init", "--initial-branch=main"]);
    fs::write(work_dir.join("a.txt"), "line1\nline2\n").unwrap();
    fs::write(work_dir.join("b.txt"), "base_b\n").unwrap();
    fs::write(work_dir.join("c.txt"), "base_c\n").unwrap();
    git_ok(&work_dir, &["add", "."]);
    git_ok(&work_dir, &["commit", "-m", "initial commit"]);
    git_ok(
        &work_dir,
        &["remote", "add", "origin", &remote_dir.to_string_lossy()],
    );
    git_ok(&work_dir, &["push", "-u", "origin", "main"]);

    git_ok(
        root.path(),
        &[
            "clone",
            &remote_dir.to_string_lossy(),
            &primary_dir.to_string_lossy(),
        ],
    );

    if trust {
        grant_trust(&primary_dir);
    }

    Fixture {
        _root: root,
        remote_dir,
        primary_dir,
        cache_dir,
    }
}

#[test]
fn mirror_1000_pr_refs_leaves_primary_git_and_ref_cache_untouched() {
    let fx = create_fixture(true);

    // Create a few distinct PR commits on a seed checkout and push 1,005 PR refs
    // (`refs/pull/1/head` .. `refs/pull/1005/head`) directly into the bare remote.
    let seed = fx._root.path().join("seed");
    git_ok(&seed, &["checkout", "-b", "pr-a", "main"]);
    fs::write(seed.join("a.txt"), "line1\nline2\npr_a\n").unwrap();
    git_ok(&seed, &["commit", "-am", "PR A change"]);
    let oid_a = git_ok(&seed, &["rev-parse", "HEAD"]);
    git_ok(&seed, &["push", "origin", "HEAD:refs/pull/1/head"]);

    git_ok(&seed, &["checkout", "-b", "pr-b", "main"]);
    fs::write(seed.join("b.txt"), "base_b\npr_b\n").unwrap();
    git_ok(&seed, &["commit", "-am", "PR B change"]);
    let oid_b = git_ok(&seed, &["rev-parse", "HEAD"]);
    git_ok(&seed, &["push", "origin", "HEAD:refs/pull/2/head"]);

    let mut batch = String::new();
    for n in 3..=1005u64 {
        let oid = if n % 2 == 0 { &oid_b } else { &oid_a };
        batch.push_str(&format!("update refs/pull/{n}/head {oid}\n"));
    }
    git_stdin_ok(&fx.remote_dir, &["update-ref", "--stdin"], &batch);

    // Snapshot primary `.git` directory and ref surfaces BEFORE mirroring.
    let primary_git = fx.primary_dir.join(".git");
    let primary_str = fx.primary_dir.to_string_lossy().into_owned();
    let before_files = snapshot_git_dir(&primary_git);
    let before_named = graph::refs::list_ref_decorations(&primary_str, RefScope::Named)
        .expect("list_ref_decorations Named before");
    let before_all = graph::refs::list_ref_decorations(&primary_str, RefScope::All)
        .expect("list_ref_decorations All before");
    let before_hidden =
        graph::refs::probe_hidden_history(&primary_str).expect("probe_hidden_history before");

    let report = sync_shadow_mirror_in_cache(
        &fx.primary_dir.to_string_lossy(),
        &fx.cache_dir,
        ShadowMirrorSyncOptions {
            remote_name: Some("origin".into()),
            target_branch: Some("main".into()),
            max_prs: Some(1_100),
            max_cache_bytes: None,
            forge_kind: None,
        },
    )
    .expect("sync 1,005 PR refs");

    assert_eq!(report.fetched_refs, 1_005);
    assert_eq!(report.indexed_prs, 1_005);
    assert!(!report.truncated);
    assert!(report.errors.is_empty(), "errors: {:?}", report.errors);

    // Verify alternates file points to primary objects dir.
    let alternates = fs::read_to_string(
        Path::new(&report.mirror_path)
            .join("objects")
            .join("info")
            .join("alternates"),
    )
    .expect("alternates file");
    let expected_objects = primary_git.join("objects").canonicalize().unwrap();
    assert_eq!(alternates.trim(), expected_objects.to_string_lossy());

    // Primary `.git` directory must have ZERO added, removed, or modified files.
    let after_files = snapshot_git_dir(&primary_git);
    assert_eq!(
        before_files, after_files,
        "primary .git directory must remain completely untouched by shadow mirroring"
    );

    // `RefScope::Named`, `RefScope::All`, and hidden history probe must be unaffected.
    let after_named = graph::refs::list_ref_decorations(&primary_str, RefScope::Named)
        .expect("list_ref_decorations Named after");
    let after_all = graph::refs::list_ref_decorations(&primary_str, RefScope::All)
        .expect("list_ref_decorations All after");
    let after_hidden =
        graph::refs::probe_hidden_history(&primary_str).expect("probe_hidden_history after");
    assert_eq!(
        before_named.decorations.len(),
        after_named.decorations.len()
    );
    assert_eq!(before_all.decorations.len(), after_all.decorations.len());
    assert_eq!(before_all.other_dropped, after_all.other_dropped);
    assert_eq!(before_hidden.commits, after_hidden.commits);
    assert_eq!(before_hidden.namespaces, after_hidden.namespaces);
}

#[test]
fn multi_signal_clustering_groups_exact_context_shifted_and_rebased_stacks_offline() {
    let fx = create_fixture(true);
    let seed = fx._root.path().join("seed");
    let base_v1 = git_ok(&seed, &["rev-parse", "main"]);

    // Advance `main` to `base_v2` by updating `b.txt`.
    fs::write(seed.join("b.txt"), "base_b\nlanded_on_main\n").unwrap();
    git_ok(&seed, &["commit", "-am", "advance main b.txt"]);
    git_ok(&seed, &["push", "origin", "main"]);
    git_ok(&fx.primary_dir, &["pull", "--ff-only", "origin", "main"]);

    // Tier 1 (Exact Patch-ID): PR #10 and PR #11 make the exact same change on `main`
    // with different commit messages.
    git_ok(&seed, &["checkout", "-b", "pr-10", "main"]);
    fs::write(seed.join("c.txt"), "base_c\nexact_dup_feature\n").unwrap();
    git_ok(&seed, &["commit", "-am", "PR 10: add feature"]);
    git_ok(&seed, &["push", "origin", "HEAD:refs/pull/10/head"]);

    git_ok(&seed, &["checkout", "-b", "pr-11", "main"]);
    fs::write(seed.join("c.txt"), "base_c\nexact_dup_feature\n").unwrap();
    git_ok(&seed, &["commit", "-am", "PR 11: duplicate implementation"]);
    git_ok(&seed, &["push", "origin", "HEAD:refs/pull/11/head"]);

    // Tier 2 (Identical Merged Tree, different canonical patch-id):
    // PR #20 branches from `base_v1` and edits `a.txt`.
    // PR #21 branches from `base_v1`, includes `b.txt`'s already-landed change AND edits `a.txt`.
    // Their canonical diffs vs `base_v1` differ (so canonical `patch-id` differs),
    // yet merging either into `main` via `git merge-tree --write-tree` produces the EXACT same tree!
    git_ok(&seed, &["checkout", "-b", "pr-20", &base_v1]);
    fs::write(seed.join("a.txt"), "line1\nline2\nmerged_tree_feature\n").unwrap();
    git_ok(&seed, &["commit", "-am", "PR 20: edit a.txt on base_v1"]);
    git_ok(&seed, &["push", "origin", "HEAD:refs/pull/20/head"]);

    git_ok(&seed, &["checkout", "-b", "pr-21", &base_v1]);
    fs::write(seed.join("b.txt"), "base_b\nlanded_on_main\n").unwrap();
    fs::write(seed.join("a.txt"), "line1\nline2\nmerged_tree_feature\n").unwrap();
    git_ok(
        &seed,
        &["commit", "-am", "PR 21: edit a.txt with context shift"],
    );
    git_ok(&seed, &["push", "origin", "HEAD:refs/pull/21/head"]);

    // Tier 3 (Shared Commit-Set Overlap / Rebased Stack):
    // PR #30 has [C1, C2] and PR #31 has [C1_rebased, C3].
    git_ok(&seed, &["checkout", "-b", "pr-30", "main"]);
    fs::write(seed.join("shared_stack.txt"), "shared commit content\n").unwrap();
    git_ok(&seed, &["add", "shared_stack.txt"]);
    git_ok(&seed, &["commit", "-m", "shared stack commit C1"]);
    fs::write(seed.join("only_30.txt"), "only in PR 30\n").unwrap();
    git_ok(&seed, &["add", "only_30.txt"]);
    git_ok(&seed, &["commit", "-m", "PR 30 unique commit C2"]);
    git_ok(&seed, &["push", "origin", "HEAD:refs/pull/30/head"]);

    git_ok(&seed, &["checkout", "-b", "pr-31", "main"]);
    fs::write(seed.join("shared_stack.txt"), "shared commit content\n").unwrap();
    git_ok(&seed, &["add", "shared_stack.txt"]);
    git_ok(&seed, &["commit", "-m", "rebased shared commit C1'"]);
    fs::write(seed.join("only_31.txt"), "only in PR 31\n").unwrap();
    git_ok(&seed, &["add", "only_31.txt"]);
    git_ok(&seed, &["commit", "-m", "PR 31 unique commit C3"]);
    git_ok(&seed, &["push", "origin", "HEAD:refs/pull/31/head"]);

    let sync = sync_shadow_mirror_in_cache(
        &fx.primary_dir.to_string_lossy(),
        &fx.cache_dir,
        ShadowMirrorSyncOptions {
            remote_name: Some("origin".into()),
            target_branch: Some("main".into()),
            max_prs: None,
            max_cache_bytes: None,
            forge_kind: None,
        },
    )
    .expect("sync 6 PRs");
    assert_eq!(sync.indexed_prs, 6);

    // Delete the remote completely to prove clustering and dry-run plan export are 100% offline.
    fs::remove_dir_all(&fx.remote_dir).expect("remove remote to prove offline mode");

    let clusters = query_shadow_mirror_clusters_in_cache(
        &fx.primary_dir.to_string_lossy(),
        &fx.cache_dir,
        Some(1),
    )
    .expect("offline cluster query");

    assert_eq!(clusters.indexed_pr_count, 6);
    assert_eq!(
        clusters.exact_patch_id_clusters, 1,
        "clusters: {clusters:?}"
    );
    assert_eq!(
        clusters.identical_merged_tree_clusters, 1,
        "clusters: {clusters:?}"
    );
    assert_eq!(
        clusters.shared_commit_set_clusters, 1,
        "clusters: {clusters:?}"
    );

    let exact = clusters
        .clusters
        .iter()
        .find(|c| c.tier == ClusterTier::ExactPatchId)
        .unwrap();
    let exact_nums: Vec<u64> = exact.prs.iter().map(|p| p.pr_number).collect();
    assert_eq!(exact_nums, vec![10, 11]);

    let tree = clusters
        .clusters
        .iter()
        .find(|c| c.tier == ClusterTier::IdenticalMergedTree)
        .unwrap();
    let tree_nums: Vec<u64> = tree.prs.iter().map(|p| p.pr_number).collect();
    assert_eq!(tree_nums, vec![20, 21]);

    let shared = clusters
        .clusters
        .iter()
        .find(|c| c.tier == ClusterTier::SharedCommitSet)
        .unwrap();
    let shared_nums: Vec<u64> = shared.prs.iter().map(|p| p.pr_number).collect();
    assert_eq!(shared_nums, vec![30, 31]);
    assert_eq!(shared.shared_commit_count, 1);

    // Verify strictly dry-run deduplication plan with zero remote mutations.
    let plan = export_shadow_mirror_dedup_plan_in_cache(
        &fx.primary_dir.to_string_lossy(),
        &fx.cache_dir,
        Some(1),
    )
    .expect("export dry-run dedup plan");
    assert!(plan.dry_run);
    assert!(plan.requires_human_approval);
    assert_eq!(plan.remote_mutations_executed, 0);
    assert_eq!(plan.total_clusters, 3);
    assert_eq!(plan.total_candidate_duplicates, 3);
}

#[test]
fn primary_gc_and_object_repack_triggers_clean_shadow_mirror_recovery() {
    let fx = create_fixture(true);
    let seed = fx._root.path().join("seed");
    git_ok(&seed, &["checkout", "-b", "pr-1", "main"]);
    fs::write(seed.join("a.txt"), "line1\nline2\nfrom_pr_1\n").unwrap();
    git_ok(&seed, &["commit", "-am", "PR 1"]);
    git_ok(&seed, &["push", "origin", "HEAD:refs/pull/1/head"]);

    let first = sync_shadow_mirror_in_cache(
        &fx.primary_dir.to_string_lossy(),
        &fx.cache_dir,
        ShadowMirrorSyncOptions::default(),
    )
    .expect("initial sync");
    assert!(!first.recovered_from_gc);
    assert_eq!(first.rebuilt_count, 0);
    assert_eq!(first.indexed_prs, 1);

    // Run aggressive GC/repack in primary and invalidate the shadow mirror's alternates
    // to simulate primary object repacking/deletion breaking alternate resolution.
    git_ok(&fx.primary_dir, &["gc", "--prune=now", "--aggressive"]);
    let alternates_path = Path::new(&first.mirror_path)
        .join("objects")
        .join("info")
        .join("alternates");
    fs::write(&alternates_path, "/nonexistent/invalidated/objects\n").unwrap();

    let second = sync_shadow_mirror_in_cache(
        &fx.primary_dir.to_string_lossy(),
        &fx.cache_dir,
        ShadowMirrorSyncOptions::default(),
    )
    .expect("recovery sync after primary GC");

    assert!(second.recovered_from_gc);
    assert_eq!(second.rebuilt_count, 1);
    assert_eq!(second.indexed_prs, 1);
    assert!(second.errors.is_empty());

    // Primary repository must pass `git fsck` with zero corruption.
    git_ok(&fx.primary_dir, &["fsck", "--full"]);
}

#[test]
fn partial_clone_is_refused_before_provisioning_shadow_mirror() {
    let fx = create_fixture(true);
    git_ok(
        &fx.primary_dir,
        &["config", "remote.origin.promisor", "true"],
    );

    let err = sync_shadow_mirror_in_cache(
        &fx.primary_dir.to_string_lossy(),
        &fx.cache_dir,
        ShadowMirrorSyncOptions::default(),
    )
    .expect_err("partial clone must be refused");

    let msg = err.message().to_lowercase();
    assert!(
        msg.contains("partial") || msg.contains("promisor"),
        "expected partial-clone refusal, got: {msg}"
    );
    // Zero mirror directories should have been created.
    let mirror_parent = fx.cache_dir.join("shadow-mirrors");
    assert!(
        !mirror_parent.exists(),
        "shadow-mirrors directory must not be created for partial clones"
    );
}

#[test]
fn untrusted_repository_is_refused_by_validate_repo() {
    let fx = create_fixture(false);

    assert!(sync_shadow_mirror_in_cache(
        &fx.primary_dir.to_string_lossy(),
        &fx.cache_dir,
        ShadowMirrorSyncOptions::default(),
    )
    .is_err());
    assert!(query_shadow_mirror_clusters_in_cache(
        &fx.primary_dir.to_string_lossy(),
        &fx.cache_dir,
        None,
    )
    .is_err());
    assert!(export_shadow_mirror_dedup_plan_in_cache(
        &fx.primary_dir.to_string_lossy(),
        &fx.cache_dir,
        None,
    )
    .is_err());
}

#[test]
fn disk_space_budget_prunes_shadow_mirror_without_touching_primary() {
    let fx = create_fixture(true);
    let seed = fx._root.path().join("seed");
    for n in 1..=6u64 {
        git_ok(&seed, &["checkout", "-B", &format!("pr-{n}"), "main"]);
        fs::write(seed.join(format!("file_{n}.txt")), format!("content {n}\n")).unwrap();
        git_ok(&seed, &["add", "."]);
        git_ok(&seed, &["commit", "-m", &format!("PR {n}")]);
        git_ok(
            &seed,
            &["push", "origin", &format!("HEAD:refs/pull/{n}/head")],
        );
    }

    let before_primary = snapshot_git_dir(&fx.primary_dir.join(".git"));
    let report = sync_shadow_mirror_in_cache(
        &fx.primary_dir.to_string_lossy(),
        &fx.cache_dir,
        ShadowMirrorSyncOptions {
            remote_name: Some("origin".into()),
            target_branch: Some("main".into()),
            max_prs: Some(6),
            // Tiny budget forces pruning of oldest PR refs + local repack inside shadow mirror.
            max_cache_bytes: Some(1),
            forge_kind: None,
        },
    )
    .expect("sync with tight disk budget");

    assert!(
        report.pruned_refs > 0,
        "expected pruning under tight disk budget, got: {report:?}"
    );
    let after_primary = snapshot_git_dir(&fx.primary_dir.join(".git"));
    assert_eq!(before_primary, after_primary);
}
