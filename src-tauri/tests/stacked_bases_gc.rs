//! Integration tests for bounded automatic garbage collection of shared DevMap
//! base snapshots under `<common_git_dir>/devmap/bases/`, including policy
//! eviction (orphaned donors, byte cap, age, protected key, stale staging dirs),
//! concurrent lock contention, and asynchronous teardown cleanup from
//! `remove_worktree_with`.

mod common;

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use devmap_extract::paths::registered_common_git_dir;
use devmap_query::stacked::{
    base_generation_dir, bases_root_dir, gc_bases_best_effort, gc_bases_with_policy, BaseKey,
    BaseManifest, GcBasesPolicy, BACKGROUND_GC_LOCK_WAIT, BASES_LOCK_WAIT, STACK_FORMAT_VERSION,
};
use devmap_store::schema::CURRENT_SCHEMA_VERSION;
use devmap_store::Store;

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

fn temp_dir(label: &str) -> PathBuf {
    common::unmetered_spawns();
    let seq = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "waylode-stacked-bases-gc-{label}-{}-{seq}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn init_git_repo(dir: &Path) -> PathBuf {
    fs::create_dir_all(dir).unwrap();
    common::run_git(dir, &["init", "-b", "main"]);
    fs::write(dir.join("README.md"), "hello\n").unwrap();
    common::run_git(dir, &["add", "."]);
    common::run_git(dir, &["commit", "-m", "initial"]);
    let canon = dir.canonicalize().unwrap();
    common::trust_repo(&canon);
    canon
}

fn add_worktree(main_repo: &Path, parent: &Path, name: &str) -> PathBuf {
    let wt = parent.join(name);
    common::run_git(
        main_repo,
        &["worktree", "add", "-b", name, wt.to_str().unwrap()],
    );
    let canon = wt.canonicalize().unwrap();
    common::trust_repo(&canon);
    canon
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn write_synthetic_base(
    common_git_dir: &Path,
    donor_root: &Path,
    generation_id: u32,
    head_char: char,
    created_at_unix_ms: u64,
    payload_bytes: usize,
) -> (BaseKey, PathBuf) {
    let head_sha: String = std::iter::repeat_n(head_char, 40).collect();
    let epoch: String = std::iter::repeat_n('a', 32).collect();
    let key = BaseKey::new(generation_id, &head_sha, donor_root, &epoch).unwrap();
    let dir = base_generation_dir(common_git_dir, &key);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("base.sqlite"), vec![0x5Au8; payload_bytes]).unwrap();
    let manifest = BaseManifest {
        format_version: STACK_FORMAT_VERSION,
        generation_id,
        schema_version: CURRENT_SCHEMA_VERSION,
        source_repo_root: donor_root.to_string_lossy().into_owned(),
        head_sha,
        epoch,
        created_at_unix_ms,
        base_sqlite_sha256: "0".repeat(64),
        csr_sha256: None,
    };
    fs::write(
        dir.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    (key, dir)
}

#[test]
fn gc_policy_enforces_byte_cap_max_age_and_protected_key() {
    let root = temp_dir("cap-age-protect");
    let main = init_git_repo(&root.join("main"));
    let donor_a = add_worktree(&main, &root, "donor-a");
    let donor_b = add_worktree(&main, &root, "donor-b");
    let common = registered_common_git_dir(&main).unwrap();

    let now = now_unix_ms();
    // Expired snapshot for main (10 days old)
    let (_, old_main_dir) = write_synthetic_base(
        &common,
        &main,
        1,
        '1',
        now.saturating_sub(10 * 24 * 60 * 60 * 1000),
        8192,
    );
    // Two active donors with fresh snapshots: donor_a older than donor_b
    let (_, donor_a_dir) = write_synthetic_base(&common, &donor_a, 2, '2', now - 5_000, 16_384);
    let (donor_b_key, donor_b_dir) =
        write_synthetic_base(&common, &donor_b, 3, '3', now - 1_000, 16_384);

    // Byte cap allows only one 16 KiB snapshot (+ manifest), and donor_b is protected.
    let policy = GcBasesPolicy {
        max_bytes: Some(20_000),
        max_age: Some(Duration::from_secs(7 * 24 * 60 * 60)),
        protected_key: Some(donor_b_key),
        stage_grace_window: None,
        lock_wait: BASES_LOCK_WAIT,
    };
    let report = gc_bases_with_policy(&common, &policy).unwrap();
    assert_eq!(report.retained_generations, vec![3]);
    assert_eq!(report.removed_generations, vec![1, 2]);
    assert_eq!(report.removed_orphaned_donors, 0);
    assert!(report.reclaimed_bytes >= 8192 + 16_384);
    assert!(report.retained_bytes <= 20_000);
    assert!(!old_main_dir.exists());
    assert!(!donor_a_dir.exists());
    assert!(donor_b_dir.is_dir());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn gc_policy_reclaims_stale_stages_and_preserves_fresh_stages() {
    let root = temp_dir("stale-stages");
    let main = init_git_repo(&root.join("main"));
    let common = registered_common_git_dir(&main).unwrap();
    let bases_dir = bases_root_dir(&common);
    fs::create_dir_all(&bases_dir).unwrap();

    let stale = bases_dir.join(".stage-gen-1-111111111111-aaaaaaaa-1234-1");
    let fresh = bases_dir.join(".stage-gen-2-222222222222-bbbbbbbb-1234-2");
    fs::create_dir_all(&stale).unwrap();
    fs::write(stale.join("base.sqlite"), vec![1u8; 4096]).unwrap();

    std::thread::sleep(Duration::from_millis(80));
    fs::create_dir_all(&fresh).unwrap();
    fs::write(fresh.join("base.sqlite"), vec![2u8; 4096]).unwrap();

    let report = gc_bases_with_policy(
        &common,
        &GcBasesPolicy {
            stage_grace_window: Some(Duration::from_millis(50)),
            lock_wait: BACKGROUND_GC_LOCK_WAIT,
            ..GcBasesPolicy::default()
        },
    )
    .unwrap();

    assert_eq!(report.removed_stale_stages, 1);
    assert!(report.reclaimed_bytes >= 4096);
    assert!(!stale.exists());
    assert!(fresh.is_dir());

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn remove_worktree_with_triggers_async_orphaned_donor_gc() {
    let root = temp_dir("teardown-orphan");
    let main = init_git_repo(&root.join("main"));
    let donor = add_worktree(&main, &root, "donor-wt");
    let common = registered_common_git_dir(&main).unwrap();

    let now = now_unix_ms();
    let (_, main_snap) = write_synthetic_base(&common, &main, 1, 'a', now, 4096);
    let (_, donor_snap) = write_synthetic_base(&common, &donor, 2, 'b', now, 8192);
    assert!(main_snap.is_dir());
    assert!(donor_snap.is_dir());

    let removal = waylode_lib::engine::worktree::remove_worktree_with(
        main.to_str().unwrap(),
        donor.to_str().unwrap(),
        true,
        &mut |p| fs::remove_dir_all(p),
    )
    .expect("remove_worktree_with must succeed");
    assert!(removal.cleanup_error.is_none());

    // Async teardown GC should evict the removed donor's snapshot while keeping main's.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && donor_snap.exists() {
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(
        !donor_snap.exists(),
        "teardown GC must asynchronously evict orphaned donor snapshot"
    );
    assert!(
        main_snap.is_dir(),
        "active main checkout snapshot must be retained"
    );

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn remove_worktree_with_does_not_block_or_fail_when_bases_lock_is_held() {
    let root = temp_dir("teardown-lock-held");
    let main = init_git_repo(&root.join("main"));
    let donor = add_worktree(&main, &root, "donor-locked");
    let common = registered_common_git_dir(&main).unwrap();
    let bases_dir = bases_root_dir(&common);

    let now = now_unix_ms();
    let (_, donor_snap) = write_synthetic_base(&common, &donor, 1, 'c', now, 4096);
    assert!(donor_snap.is_dir());

    // Simulate another process holding `<common_git_dir>/devmap/bases/.lock`.
    let held = Store::lock_file_at(&bases_dir.join(".lock"), Duration::from_secs(5)).unwrap();

    // Direct best-effort GC yields cleanly within its short timeout.
    let best_effort = gc_bases_best_effort(
        &common,
        &GcBasesPolicy {
            lock_wait: Duration::from_millis(120),
            ..GcBasesPolicy::default()
        },
    )
    .expect("best-effort GC must not fail under lock contention");
    assert!(best_effort.skipped_due_to_lock);

    // `remove_worktree_with` must complete promptly and without error while the lock is held.
    let started = Instant::now();
    let removal = waylode_lib::engine::worktree::remove_worktree_with(
        main.to_str().unwrap(),
        donor.to_str().unwrap(),
        true,
        &mut |p| fs::remove_dir_all(p),
    )
    .expect("remove_worktree_with must succeed even when bases lock is held");
    assert!(removal.cleanup_error.is_none());
    assert!(
        started.elapsed() < common::env::coverage_relaxed(Duration::from_secs(5)),
        "remove_worktree_with must not block on held bases lock"
    );

    // Wait past BACKGROUND_GC_LOCK_WAIT so the background teardown thread yields cleanly.
    std::thread::sleep(BACKGROUND_GC_LOCK_WAIT + Duration::from_millis(200));
    assert!(
        donor_snap.is_dir(),
        "while bases lock is held, teardown GC yields without mutating bases/"
    );
    drop(held);

    // Once the lock is released, a subsequent GC pass reclaims the orphaned snapshot.
    let report = gc_bases_with_policy(&common, &GcBasesPolicy::default()).unwrap();
    assert_eq!(report.removed_orphaned_donors, 1);
    assert!(!donor_snap.exists());

    let _ = fs::remove_dir_all(&root);
}
