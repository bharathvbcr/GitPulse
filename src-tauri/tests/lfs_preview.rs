// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Headless-runnable integration tests and repeated-run timing checks for
//! bounded local Git LFS object previews (`waylode_lib::engine::lfs`).

use std::fs::{self, File};
use std::path::Path;
use std::time::Instant;
use waylode_lib::engine::budget;
use waylode_lib::engine::lfs::{
    is_lfs_missing_error, lock_argv, locks_argv, parse_lfs_locks_json, parse_lfs_ls_files,
    parse_lfs_track_rules, parse_lfs_version, read_lfs_object_preview, read_lfs_status,
    resolve_lfs_object_path, track_argv, unlock_argv, untrack_argv, validate_lfs_lock_id,
    validate_lfs_oid, validate_lfs_pattern, validate_lfs_repo_path, LfsTrackRule,
};
use waylode_lib::ipc_error::CommandError;

mod common;

const VALID_OID: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn init_trusted_repo(dir: &Path) {
    common::unmetered_spawns();
    common::run_git(dir, &["init", "-q"]);
    fs::write(dir.join("README.md"), "hello\n").unwrap();
    common::run_git(dir, &["add", "README.md"]);
    common::run_git(dir, &["commit", "-q", "-m", "init"]);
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
    init_trusted_repo(&main_repo);
    common::run_git(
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
    common::trust_repo(&wt_repo);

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

#[test]
fn lfs_validators_and_argv_builders_reject_flags_and_traversal() {
    assert_eq!(validate_lfs_pattern("*.psd").unwrap(), "*.psd");
    assert_eq!(
        validate_lfs_pattern("assets/*.bin").unwrap(),
        "assets/*.bin"
    );
    for bad in [
        "",
        "   ",
        "--lockable",
        "-v",
        ":(top)*.psd",
        "../secret.bin",
        "assets/../../secret.bin",
        "/etc/passwd",
        "C:\\Windows\\file.bin",
        "*.psd\n*.png",
    ] {
        assert!(
            validate_lfs_pattern(bad).is_err(),
            "expected invalid pattern to fail: {bad:?}"
        );
    }

    assert_eq!(
        validate_lfs_repo_path("assets/hero.png").unwrap(),
        "assets/hero.png"
    );
    for bad in [
        "",
        "   ",
        "--force",
        "-f",
        ":(literal)a.png",
        "../escape.png",
        "a/../../b.png",
        "a\\..\\b.png",
        "/abs/path.png",
        "D:file.png",
        "bad\0path.png",
    ] {
        assert!(
            validate_lfs_repo_path(bad).is_err(),
            "expected invalid repo path to fail: {bad:?}"
        );
    }

    assert_eq!(validate_lfs_lock_id("12345").unwrap(), "12345");
    for bad in ["", "  ", "--force", "-1", "../12", "12 34", "a/b", "12..34"] {
        assert!(
            validate_lfs_lock_id(bad).is_err(),
            "expected invalid lock id to fail: {bad:?}"
        );
    }

    let track = track_argv("*.psd", true).unwrap();
    assert!(track.vouched());
    assert_eq!(
        &*track.args(),
        &["lfs", "track", "--lockable", "--", "*.psd"]
    );
    let untrack = untrack_argv("*.psd").unwrap();
    assert!(untrack.vouched());
    assert_eq!(&*untrack.args(), &["lfs", "untrack", "--", "*.psd"]);
    let locks = locks_argv(Some("assets/hero.png")).unwrap();
    assert_eq!(
        &*locks.args(),
        &["lfs", "locks", "--json", "--path=assets/hero.png"]
    );
    let lock = lock_argv("assets/hero.png").unwrap();
    assert!(lock.vouched());
    assert_eq!(&*lock.args(), &["lfs", "lock", "--", "assets/hero.png"]);
    let unlock = unlock_argv(None, Some("42"), true).unwrap();
    assert!(unlock.vouched());
    assert_eq!(&*unlock.args(), &["lfs", "unlock", "--force", "--id", "42"]);
    assert!(unlock_argv(None, None, false).is_err());
}

#[test]
fn lfs_parsers_handle_rules_truncation_and_missing_binary() {
    assert_eq!(
        parse_lfs_version("git-lfs/3.5.1 (GitHub; linux amd64)\n"),
        Some("git-lfs/3.5.1 (GitHub; linux amd64)".to_string())
    );
    let track_out = "\
Listing tracked patterns
    *.psd (.gitattributes)
    assets/*.bin (assets/.gitattributes) [lockable]
Listing excluded patterns
    vendor/** (.gitattributes)
";
    assert_eq!(
        parse_lfs_track_rules(track_out),
        vec![
            LfsTrackRule {
                pattern: "*.psd".into(),
                source: ".gitattributes".into(),
                lockable: false,
            },
            LfsTrackRule {
                pattern: "assets/*.bin".into(),
                source: "assets/.gitattributes".into(),
                lockable: true,
            },
        ]
    );

    let ls_out = format!(
        "{VALID_OID} * assets/hero (final).png (1.5 MB)\n{VALID_OID} - models/mesh.glb (42 B)\n{VALID_OID} * docs/spec.pdf\n"
    );
    let (files, truncated, total) = parse_lfs_ls_files(&ls_out, 2);
    assert!(truncated);
    assert_eq!(total, 3);
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].path, "assets/hero (final).png");
    assert!(files[0].downloaded);
    assert_eq!(files[0].size.as_deref(), Some("1.5 MB"));
    assert!(!files[1].downloaded);

    let locks_json = r#"[
        {"id":"101","path":"assets/hero.png","owner":{"name":"Alice"},"locked_at":"2026-01-01T00:00:00Z"},
        {"id":"102","path":"models/mesh.glb","owner":{"name":""},"locked_at":null},
        {"id":"103","path":"audio/theme.wav"}
    ]"#;
    let (locks, locks_truncated, locks_total) = parse_lfs_locks_json(locks_json, 2).unwrap();
    assert!(locks_truncated);
    assert_eq!(locks_total, 3);
    assert_eq!(locks.len(), 2);
    assert_eq!(locks[0].owner.as_deref(), Some("Alice"));
    assert_eq!(locks[1].owner, None);

    assert!(is_lfs_missing_error(&CommandError::from(
        "git: 'lfs' is not a git command. See 'git --help'."
    )));
    assert!(is_lfs_missing_error(&CommandError::from(
        "git-lfs: command not found"
    )));
    assert!(!is_lfs_missing_error(&CommandError::from(
        "fatal: not a git repository"
    )));
}

#[test]
fn read_lfs_status_repeated_runs_on_fixture_repo() {
    let tmp = tempfile::TempDir::new().unwrap();
    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    init_trusted_repo(&repo);
    let repo_str = repo.to_str().unwrap();

    let mut samples_ms = Vec::with_capacity(5);
    let mut installed_flag = None;
    for _ in 0..5 {
        let start = Instant::now();
        let report = read_lfs_status(repo_str).expect("read_lfs_status must not fail");
        samples_ms.push(start.elapsed().as_secs_f64() * 1000.0);
        if let Some(prev) = installed_flag {
            assert_eq!(prev, report.installed);
        } else {
            installed_flag = Some(report.installed);
        }
        if report.installed {
            assert!(report.version.is_some());
        } else {
            assert_eq!(report.version, None);
            assert!(report.rules.is_empty());
            assert!(report.files.is_empty());
            assert!(!report.files_truncated);
            assert_eq!(report.total_files, 0);
        }
    }

    samples_ms.sort_by(|a, b| a.total_cmp(b));
    let min_ms = samples_ms[0];
    let median_ms = samples_ms[2];
    let max_ms = samples_ms[4];
    println!(
        "read_lfs_status 5-run timing (installed={:?}): median={:.2}ms min={:.2}ms max={:.2}ms spread={:.2}ms samples={:?}",
        installed_flag,
        median_ms,
        min_ms,
        max_ms,
        max_ms - min_ms,
        samples_ms
    );
}
