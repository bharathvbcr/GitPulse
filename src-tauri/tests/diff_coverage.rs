//! Integration tests for Git-aware working-tree and branch diff coverage in
//! `waylode_lib::analyzer::coverage::CoverageScanner`.

mod common;

use std::fs;
use std::path::Path;
use std::process::Command;
use waylode_lib::analyzer::coverage::{
    CoverageReport, CoverageScanner, CoveredLine, DiffLineRange, ScanLimits,
};
use waylode_lib::procguard::LockedSpawn;

fn init_git_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    run_git(dir.path(), &["init"]);
    run_git(dir.path(), &["config", "user.name", "Test"]);
    run_git(dir.path(), &["config", "user.email", "test@example.com"]);
    // The coverage scan writes Waylode's own state, which needs the
    // repository approved.
    common::trust_repo(dir.path());
    dir
}

fn run_git(repo: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(repo)
        .args(args)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output_locked()
        .expect("git spawn");
    assert!(
        output.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}

fn write_file(repo: &Path, rel: &str, content: &str) {
    let path = repo.join(rel);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create_dir_all");
    }
    fs::write(&path, content).expect("write");
}

#[test]
fn working_tree_diff_coverage_and_uninstrumented_files() {
    common::unmetered_spawns();
    let repo = init_git_repo();
    write_file(repo.path(), "Cargo.toml", "[package]\nname = \"demo\"\n");
    write_file(
        repo.path(),
        "src/lib.rs",
        "fn a() {}\nfn b() {}\nfn c() {}\nfn d() {}\n",
    );
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "initial"]);

    write_file(
        repo.path(),
        "src/lib.rs",
        "fn a() {}\nfn b_mod() {}\nfn c() {}\nfn d_mod() {}\nfn e_added() {}\n",
    );
    write_file(
        repo.path(),
        "src/uninstrumented.rs",
        "pub fn helper() -> i32 {\n    42\n}\n",
    );
    write_file(
        repo.path(),
        "lcov.info",
        "SF:src/lib.rs\nDA:1,1\nDA:2,3\nDA:3,1\nDA:4,0\nDA:5,0\nend_of_record\n",
    );

    let report = CoverageScanner::scan(repo.path().to_str().unwrap()).unwrap();
    // report.overall stays strictly repository-wide (3/5 = 60.0%).
    assert_eq!(report.overall.lines_found, 5);
    assert_eq!(report.overall.lines_hit, 3);
    assert_eq!(report.overall.percentage, 60.0);

    let diff = report
        .diff_coverage
        .as_ref()
        .expect("diff_coverage should be populated");
    assert_eq!(diff.mode, "working_tree");
    assert_eq!(diff.base_ref, None);
    assert!(diff.base_oid.is_some());
    assert!(!diff.truncated);
    assert_eq!(diff.totals.lines_found, 3);
    assert_eq!(diff.totals.lines_hit, 1);
    assert_eq!(diff.totals.percentage, 33.3);
    assert_eq!(
        diff.uninstrumented_files,
        vec!["src/uninstrumented.rs".to_string()]
    );

    let lib_diff = diff
        .files
        .iter()
        .find(|f| f.path == "src/lib.rs")
        .expect("src/lib.rs in diff_coverage.files");
    assert_eq!(lib_diff.status, "M");
    assert!(lib_diff.instrumented);
    assert_eq!(lib_diff.changed_lines_found, 3);
    assert_eq!(lib_diff.changed_lines_hit, 1);
    assert_eq!(
        lib_diff.changed_ranges,
        vec![
            DiffLineRange { start: 2, end: 2 },
            DiffLineRange { start: 4, end: 5 },
        ]
    );
    assert_eq!(
        lib_diff.uncovered_blocks,
        vec![DiffLineRange { start: 4, end: 5 }]
    );
    assert_eq!(
        lib_diff.changed_lines,
        vec![
            CoveredLine {
                line_no: 2,
                hits: 3
            },
            CoveredLine {
                line_no: 4,
                hits: 0
            },
            CoveredLine {
                line_no: 5,
                hits: 0
            },
        ]
    );

    let new_diff = diff
        .files
        .iter()
        .find(|f| f.path == "src/uninstrumented.rs")
        .expect("src/uninstrumented.rs in diff_coverage.files");
    assert_eq!(new_diff.status, "?");
    assert!(!new_diff.instrumented);
    assert_eq!(new_diff.changed_lines_total, 3);
    assert_eq!(
        new_diff.changed_ranges,
        vec![DiffLineRange { start: 1, end: 3 }]
    );
}

#[test]
fn branch_comparison_includes_committed_feature_lines() {
    common::unmetered_spawns();
    let repo = init_git_repo();
    run_git(repo.path(), &["checkout", "-b", "main"]);
    write_file(repo.path(), "Cargo.toml", "[package]\nname = \"demo\"\n");
    write_file(repo.path(), "src/lib.rs", "fn base() {}\n");
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "main base"]);

    run_git(repo.path(), &["checkout", "-b", "feature/branch-cov"]);
    write_file(
        repo.path(),
        "src/lib.rs",
        "fn base() {}\nfn feat_a() {}\nfn feat_b() {}\n",
    );
    write_file(repo.path(), "src/new_feat.rs", "pub fn run() {}\n");
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "feature commit"]);

    write_file(
        repo.path(),
        "lcov.info",
        "SF:src/lib.rs\nDA:1,1\nDA:2,5\nDA:3,0\nend_of_record\n",
    );

    let path = repo.path().to_str().unwrap();
    let wt_report = CoverageScanner::scan_with_base(path, None).unwrap();
    let wt_diff = wt_report.diff_coverage.as_ref().unwrap();
    assert_eq!(wt_diff.mode, "working_tree");
    assert!(wt_diff.files.is_empty());

    let branch_report = CoverageScanner::scan_with_base(path, Some("main")).unwrap();
    let branch_diff = branch_report.diff_coverage.as_ref().unwrap();
    assert_eq!(branch_diff.mode, "branch");
    assert_eq!(branch_diff.base_ref.as_deref(), Some("main"));
    assert!(branch_diff.base_oid.is_some());
    assert_eq!(branch_diff.totals.lines_found, 2);
    assert_eq!(branch_diff.totals.lines_hit, 1);
    assert_eq!(branch_diff.totals.percentage, 50.0);
    assert_eq!(
        branch_diff.uninstrumented_files,
        vec!["src/new_feat.rs".to_string()]
    );
}

#[test]
fn cache_invalidates_on_git_status_and_head_changes() {
    common::unmetered_spawns();
    let repo = init_git_repo();
    write_file(repo.path(), "Cargo.toml", "[package]\nname = \"demo\"\n");
    write_file(repo.path(), "src/lib.rs", "fn a() {}\n");
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "init"]);

    let path = repo.path().to_str().unwrap();
    let first = CoverageScanner::scan(path).unwrap();
    assert!(first.diff_coverage.as_ref().unwrap().files.is_empty());

    write_file(repo.path(), "src/lib.rs", "fn a() {}\nfn b() {}\n");
    write_file(
        repo.path(),
        "lcov.info",
        "SF:src/lib.rs\nDA:1,1\nDA:2,0\nend_of_record\n",
    );
    let second = CoverageScanner::scan(path).unwrap();
    assert_eq!(second.diff_coverage.as_ref().unwrap().totals.lines_found, 1);
    assert_eq!(second.diff_coverage.as_ref().unwrap().totals.lines_hit, 0);

    run_git(repo.path(), &["add", "src/lib.rs"]);
    run_git(repo.path(), &["commit", "-m", "add b"]);
    let third = CoverageScanner::scan(path).unwrap();
    assert!(third.diff_coverage.as_ref().unwrap().files.is_empty());
}

#[test]
fn legacy_coverage_report_deserializes_without_diff_coverage() {
    common::unmetered_spawns();
    let json = r#"{
        "families": [],
        "languages": [],
        "artifacts": [],
        "files": [],
        "overall": { "lines_found": 10, "lines_hit": 8, "percentage": 80.0 },
        "truncated": false
    }"#;
    let report: CoverageReport =
        serde_json::from_str(json).expect("legacy report should deserialize");
    assert!(report.diff_coverage.is_none());
    assert_eq!(report.overall.percentage, 80.0);
}

#[test]
fn diff_coverage_respects_file_cap() {
    common::unmetered_spawns();
    let repo = init_git_repo();
    write_file(repo.path(), "Cargo.toml", "[package]\nname = \"demo\"\n");
    write_file(repo.path(), "src/a.rs", "fn a() {}\n");
    write_file(repo.path(), "src/b.rs", "fn b() {}\n");
    run_git(repo.path(), &["add", "."]);
    run_git(repo.path(), &["commit", "-m", "init"]);

    write_file(repo.path(), "src/a.rs", "fn a() {}\nfn a2() {}\n");
    write_file(repo.path(), "src/b.rs", "fn b() {}\nfn b2() {}\n");

    let limits = ScanLimits {
        max_files: 1,
        ..ScanLimits::default()
    };
    let (report, _) =
        CoverageScanner::scan_with_limits_and_base(repo.path().to_str().unwrap(), limits, None)
            .unwrap();
    let diff = report.diff_coverage.as_ref().unwrap();
    assert!(diff.truncated);
    assert_eq!(diff.files.len(), 1);
}
