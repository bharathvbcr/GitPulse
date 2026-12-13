mod common;

use std::fs;
use std::path::Path;
use std::process::Command;
use tempfile::TempDir;
use waylode_lib::engine::git_reader::GitReader;
use waylode_lib::engine::investigation::{
    build_blame_args, BlameOptions, FileHistoryOptions, InvestigationEngine, LineHistoryOptions,
    PickaxeMode, PickaxeOptions,
};
use waylode_lib::procguard::LockedSpawn;

fn run_git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.invalid")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.invalid")
        .args(args)
        .output_locked()
        .expect("git command should run");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn init_repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    run_git(dir.path(), &["init", "-b", "main"]);
    run_git(dir.path(), &["config", "user.name", "Tester"]);
    run_git(
        dir.path(),
        &["config", "user.email", "tester@example.invalid"],
    );
    dir
}

#[test]
fn investigation_engine_end_to_end() {
    common::unmetered_spawns();
    let dir = init_repo();
    let repo = dir.path().to_str().unwrap();

    // 1. Space-containing file + rename + whitespace reformat + pickaxe
    fs::write(
        dir.path().join("old notes.txt"),
        "fn legacy_symbol() {\n    let x = 1;\n}\n",
    )
    .unwrap();
    run_git(dir.path(), &["add", "old notes.txt"]);
    run_git(dir.path(), &["commit", "-m", "add legacy_symbol"]);
    let first_oid = run_git(dir.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();

    run_git(dir.path(), &["mv", "old notes.txt", "new notes.txt"]);
    run_git(dir.path(), &["commit", "-m", "rename notes file"]);

    fs::write(
        dir.path().join("new notes.txt"),
        "fn legacy_symbol() {\n        let x = 1;\n}\n",
    )
    .unwrap();
    run_git(dir.path(), &["add", "new notes.txt"]);
    run_git(dir.path(), &["commit", "-m", "reindent x"]);
    let reindent_oid = run_git(dir.path(), &["rev-parse", "HEAD"])
        .trim()
        .to_string();

    fs::write(
        dir.path().join("new notes.txt"),
        "fn modern_symbol() {\n        let x = 1;\n}\n",
    )
    .unwrap();
    run_git(dir.path(), &["add", "new notes.txt"]);
    run_git(dir.path(), &["commit", "-m", "remove legacy_symbol"]);

    // Rename-following file history with spaces
    let fh = InvestigationEngine::file_history(
        repo,
        "new notes.txt",
        &FileHistoryOptions {
            follow: true,
            max_commits: Some(10),
            ..Default::default()
        },
        &|| false,
    )
    .unwrap();
    assert_eq!(fh.entries.len(), 4);
    assert_eq!(
        fh.entries[2].previous_path.as_deref(),
        Some("old notes.txt")
    );
    assert_eq!(fh.entries[3].path, "old notes.txt");

    // Pickaxe -S and -G
    let ps = InvestigationEngine::pickaxe(
        repo,
        "legacy_symbol",
        &PickaxeOptions {
            mode: PickaxeMode::String,
            ..Default::default()
        },
        &|| false,
    )
    .unwrap();
    assert_eq!(ps.hits.len(), 2);
    assert_eq!(ps.hits[0].summary, "remove legacy_symbol");
    assert_eq!(ps.hits[1].summary, "add legacy_symbol");

    let pg = InvestigationEngine::pickaxe(
        repo,
        "legacy_.*\\(\\)",
        &PickaxeOptions {
            mode: PickaxeMode::Regex,
            ..Default::default()
        },
        &|| false,
    )
    .unwrap();
    assert_eq!(pg.hits.len(), 2);

    // Line history -L
    let lh = InvestigationEngine::line_history(
        repo,
        "new notes.txt",
        1,
        1,
        &LineHistoryOptions::default(),
        &|| false,
    )
    .unwrap();
    assert_eq!(lh.entries.len(), 2);
    assert!(lh.entries[0].patch.contains("+fn modern_symbol()"));

    // Filtered blame (-w) skips reindent commit
    let raw_blame = GitReader::get_file_blame(repo, "new notes.txt", None, None).unwrap();
    assert_eq!(raw_blame[1].commit_id, reindent_oid);

    let ws_blame = GitReader::get_file_blame(
        repo,
        "new notes.txt",
        None,
        Some(&BlameOptions {
            ignore_whitespace: true,
            ..Default::default()
        }),
    )
    .unwrap();
    assert_eq!(ws_blame[1].commit_id, first_oid);

    // --ignore-revs-file containment check
    let bad = BlameOptions {
        ignore_revs_file: Some("../escape".into()),
        ..Default::default()
    };
    assert!(build_blame_args(dir.path(), "new notes.txt", None, Some(&bad)).is_err());

    // Cancellation returns clear cancelled report
    let cancelled =
        InvestigationEngine::pickaxe(repo, "legacy_symbol", &PickaxeOptions::default(), &|| true)
            .unwrap();
    assert!(cancelled.truncated);
    assert_eq!(cancelled.truncated_reason.as_deref(), Some("cancelled"));
}
