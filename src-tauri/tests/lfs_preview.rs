//! Headless-runnable integration tests and repeated-run timing checks for
//! bounded local Git LFS object previews (`waylode_lib::engine::lfs`).

use std::fs::{self, File};
use std::path::Path;
use std::process::Command;
use std::time::Instant;
use waylode_lib::engine::budget;
use waylode_lib::engine::lfs::{
    read_lfs_object_preview, resolve_lfs_object_path, validate_lfs_oid,
};

const VALID_OID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn init_inert_repo(dir: &Path) {
    git(dir, &["init", "-q"]);
    git(dir, &["config", "user.name", "Test User"]);
    git(dir, &["config", "user.email", "test@example.com"]);
    fs::write(dir.join("README.md"), "hello\n").unwrap();
    git(dir, &["add", "README.md"]);
    git(dir, &["commit", "-q", "-m", "init"]);
}

#[test]
fn lfs_oid_validation_rejects_traversal_and_non_hex() {
    assert!(validate_lfs_oid(VALID_OID).is_ok());
    for bad in [
        "",
        "short",
        &"A".repeat(64),
        &format!("../{}", "a".repeat(61)),
        &format!("{}/{}", "a".repeat(31), "b".repeat(32)),
        &format!("{}.{}", "a".repeat(31), "b".repeat(32)),
        &format!("z{}", "a".repeat(63)),
    ] {
        assert!(validate_lfs_oid(bad).is_err(), "expected failure for {bad}");
    }
}

#[test]
fn lfs_preview_handles_missing_valid_image_oversize_and_worktree_common_dir() {
    let tmp = tempfile::TempDir::new().unwrap();
    let main_repo = tmp.path().join("main");
    let wt_repo = tmp.path().join("wt");
    fs::create_dir_all(&main_repo).unwrap();
    init_inert_repo(&main_repo);
    git(
        &main_repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "wt-branch",
            wt_repo.to_str().unwrap(),
        ],
    );

    let main_str = main_repo.to_str().unwrap();
    let wt_str = wt_repo.to_str().unwrap();

    // 1. Missing object in main repo.
    let missing = read_lfs_object_preview(main_str, VALID_OID, Some("assets/hero.png"), true)
        .expect("missing object should succeed with downloaded=false");
    assert!(!missing.downloaded);
    assert_eq!(missing.size_bytes, None);
    assert!(!missing.oversize);
    assert!(missing.blob.is_none());

    // 2. Write object into main repo's common .git/lfs/objects and read it from the linked worktree.
    let obj_path = resolve_lfs_object_path(&main_repo.canonicalize().unwrap(), VALID_OID).unwrap();
    fs::create_dir_all(obj_path.parent().unwrap()).unwrap();
    let png_bytes: &[u8] = &[
        0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d,
    ];
    fs::write(&obj_path, png_bytes).unwrap();

    let wt_preview = read_lfs_object_preview(wt_str, VALID_OID, Some("assets/hero.png"), true)
        .expect("worktree should resolve common git dir LFS cache");
    assert!(wt_preview.downloaded);
    assert_eq!(wt_preview.size_bytes, Some(png_bytes.len() as u64));
    assert!(!wt_preview.oversize);
    let blob = wt_preview.blob.expect("image blob should be built");
    assert!(blob.is_image);
    assert_eq!(blob.mime, "image/png");
    assert!(blob.base64.is_some());

    // 3. Oversize object returns metadata + oversize=true and blob=None without allocating.
    let oversize_oid = "f".repeat(64);
    let oversize_path =
        resolve_lfs_object_path(&main_repo.canonicalize().unwrap(), &oversize_oid).unwrap();
    fs::create_dir_all(oversize_path.parent().unwrap()).unwrap();
    let sparse = File::create(&oversize_path).unwrap();
    sparse.set_len(budget::MAX_FILE_BYTES + 1).unwrap();

    let oversize = read_lfs_object_preview(wt_str, &oversize_oid, Some("assets/huge.png"), true)
        .expect("oversize object should return metadata");
    assert!(oversize.downloaded);
    assert!(oversize.oversize);
    assert_eq!(oversize.size_bytes, Some(budget::MAX_FILE_BYTES + 1));
    assert!(oversize.blob.is_none());

    // 4. Repeated-run timing check (>= 10 iterations) for local object preview reads.
    let mut samples_us = Vec::with_capacity(15);
    for _ in 0..15 {
        let start = Instant::now();
        let preview =
            read_lfs_object_preview(wt_str, VALID_OID, Some("assets/hero.png"), true).unwrap();
        let elapsed_us = start.elapsed().as_micros();
        assert!(preview.downloaded && preview.blob.is_some());
        samples_us.push(elapsed_us);
    }
    samples_us.sort_unstable();
    let median_us = samples_us[samples_us.len() / 2];
    let spread_us = samples_us[samples_us.len() - 1] - samples_us[0];
    println!(
        "read_lfs_object_preview benchmark (n={}): median={}us, spread={}us (min={}us, max={}us)",
        samples_us.len(),
        median_us,
        spread_us,
        samples_us[0],
        samples_us[samples_us.len() - 1]
    );
}
