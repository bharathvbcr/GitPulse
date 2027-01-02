// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests and 50k-file repeated-run latency benchmark for
//! `--assume-unchanged` and `--skip-worktree` index flag controls.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use waylode_lib::engine::git_reader::{GitReader, IndexFlaggedFile};
use waylode_lib::engine::git_writer::{GitWriter, IndexFlagAction};

mod common;

fn init_repo() -> (tempfile::TempDir, String) {
    common::unmetered_spawns();
    let dir = tempfile::TempDir::new().unwrap();
    let root = dir.path();
    common::run_git(root, &["init", "-q"]);
    common::run_git(root, &["config", "user.email", "test@waylode.dev"]);
    common::run_git(root, &["config", "user.name", "Waylode Test"]);
    common::run_git(root, &["config", "commit.gpgsign", "false"]);
    let path = root.canonicalize().unwrap().to_string_lossy().into_owned();
    (dir, path)
}

fn git_stdin(root: &Path, args: &[&str], input: &[u8]) -> String {
    let mut child = Command::new("git")
        .args(args)
        .current_dir(root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn git");
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn set_list_clear_batch_leading_dash_and_reject_untracked() {
    let (dir, path) = init_repo();
    let root = dir.path();

    std::fs::write(root.join("plain.txt"), "plain\n").unwrap();
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    std::fs::write(root.join("b.txt"), "b\n").unwrap();
    std::fs::write(root.join("-flag.txt"), "dash\n").unwrap();
    std::fs::write(root.join("untracked.txt"), "new\n").unwrap();
    common::run_git(
        root,
        &["add", "--", "plain.txt", "a.txt", "b.txt", "-flag.txt"],
    );
    common::run_git(root, &["commit", "-q", "-m", "seed"]);

    assert!(GitReader::list_index_flagged_files(&path)
        .unwrap()
        .is_empty());

    let mut judged = Vec::new();
    let (verdicts, count) = GitWriter::set_index_flag_with(
        &path,
        &["a.txt".into(), "-flag.txt".into()],
        IndexFlagAction::AssumeUnchanged,
        |argv| {
            judged.push(argv.iter().map(|w| (*w).to_string()).collect::<Vec<_>>());
            Ok(())
        },
    )
    .expect("assume-unchanged batch");
    assert_eq!(verdicts.len(), 1);
    assert_eq!(count, 2);
    assert_eq!(
        judged[0],
        vec![
            "git",
            "update-index",
            "--assume-unchanged",
            "--",
            "a.txt",
            "-flag.txt",
        ]
    );

    let (_, count) = GitWriter::set_index_flag_with(
        &path,
        &["b.txt".into(), "-flag.txt".into()],
        IndexFlagAction::SkipWorktree,
        |_| Ok(()),
    )
    .expect("skip-worktree batch");
    assert_eq!(count, 2);

    let flagged = GitReader::list_index_flagged_files(&path).unwrap();
    assert_eq!(
        flagged,
        vec![
            IndexFlaggedFile {
                path: "-flag.txt".into(),
                assume_unchanged: true,
                skip_worktree: true,
            },
            IndexFlaggedFile {
                path: "a.txt".into(),
                assume_unchanged: true,
                skip_worktree: false,
            },
            IndexFlaggedFile {
                path: "b.txt".into(),
                assume_unchanged: false,
                skip_worktree: true,
            },
        ]
    );

    // Clearing assume-unchanged on -flag.txt leaves skip-worktree intact.
    GitWriter::set_index_flag_with(
        &path,
        &["a.txt".into(), "-flag.txt".into()],
        IndexFlagAction::NoAssumeUnchanged,
        |_| Ok(()),
    )
    .expect("clear assume-unchanged");
    let flagged = GitReader::list_index_flagged_files(&path).unwrap();
    assert_eq!(
        flagged,
        vec![
            IndexFlaggedFile {
                path: "-flag.txt".into(),
                assume_unchanged: false,
                skip_worktree: true,
            },
            IndexFlaggedFile {
                path: "b.txt".into(),
                assume_unchanged: false,
                skip_worktree: true,
            },
        ]
    );

    // Clearing skip-worktree leaves zero flagged files.
    GitWriter::set_index_flag_with(
        &path,
        &["b.txt".into(), "-flag.txt".into()],
        IndexFlagAction::NoSkipWorktree,
        |_| Ok(()),
    )
    .expect("clear skip-worktree");
    assert!(GitReader::list_index_flagged_files(&path)
        .unwrap()
        .is_empty());

    // Untracked files are rejected by git update-index with a clear error.
    let err = GitWriter::set_index_flag_with(
        &path,
        &["untracked.txt".into()],
        IndexFlagAction::AssumeUnchanged,
        |_| Ok(()),
    )
    .expect_err("untracked file must fail");
    assert!(
        err.message().contains("untracked.txt"),
        "unexpected error: {}",
        err.message()
    );
}

#[test]
fn partial_application_reported_when_later_chunk_fails() {
    let (dir, path) = init_repo();
    let root = dir.path();

    let blob = git_stdin(root, &["hash-object", "-w", "--stdin"], b"ok\n")
        .trim()
        .to_string();
    // Chunk cap is 512 paths per git update-index invocation; feed 512 tracked + 1 untracked.
    let chunk_size = 512usize;
    let mut index_info = String::new();
    let mut files = Vec::with_capacity(chunk_size + 1);
    for i in 0..chunk_size {
        let name = format!("tracked-{i:03}.txt");
        index_info.push_str(&format!("100644 blob {blob}\t{name}\n"));
        files.push(name);
    }
    git_stdin(
        root,
        &["update-index", "--index-info"],
        index_info.as_bytes(),
    );
    files.push("untracked-tail.txt".into());

    let err =
        GitWriter::set_index_flag_with(&path, &files, IndexFlagAction::AssumeUnchanged, |_| Ok(()))
            .expect_err("second chunk with untracked file must fail");
    assert!(
        err.message().contains("partly applied"),
        "expected partial-application notice, got: {}",
        err.message()
    );
    assert_eq!(
        GitReader::list_index_flagged_files(&path).unwrap().len(),
        chunk_size
    );
}

#[test]
#[ignore = "50k-file repeated-run latency benchmark; run with --ignored --nocapture"]
fn bench_index_flag_50k_files_10_runs() {
    let (dir, path) = init_repo();
    let root = dir.path();

    let blob = git_stdin(root, &["hash-object", "-w", "--stdin"], b"bench\n")
        .trim()
        .to_string();
    let mut index_info = String::with_capacity(50_000 * 64);
    for i in 0..50_000usize {
        let d = i / 500;
        index_info.push_str(&format!("100644 blob {blob}\tdir_{d:03}/file_{i:05}.txt\n"));
    }
    git_stdin(
        root,
        &["update-index", "--index-info"],
        index_info.as_bytes(),
    );

    let target = vec!["dir_000/file_00000.txt".to_string()];
    let mut set_ms = Vec::with_capacity(10);
    let mut list_ms = Vec::with_capacity(10);
    let mut clear_ms = Vec::with_capacity(10);

    for _ in 0..10 {
        let t0 = std::time::Instant::now();
        GitWriter::set_index_flag_with(
            &path,
            &target,
            IndexFlagAction::AssumeUnchanged,
            |_| Ok(()),
        )
        .unwrap();
        set_ms.push(t0.elapsed().as_secs_f64() * 1000.0);

        let t1 = std::time::Instant::now();
        let flagged = GitReader::list_index_flagged_files(&path).unwrap();
        list_ms.push(t1.elapsed().as_secs_f64() * 1000.0);
        assert_eq!(flagged.len(), 1);

        let t2 = std::time::Instant::now();
        GitWriter::set_index_flag_with(&path, &target, IndexFlagAction::NoAssumeUnchanged, |_| {
            Ok(())
        })
        .unwrap();
        clear_ms.push(t2.elapsed().as_secs_f64() * 1000.0);
    }

    let stats = |mut v: Vec<f64>| {
        v.sort_by(|a, b| a.total_cmp(b));
        let min = v[0];
        let max = v[v.len() - 1];
        let median = (v[4] + v[5]) / 2.0;
        (median, min, max)
    };
    let (set_med, set_min, set_max) = stats(set_ms);
    let (list_med, list_min, list_max) = stats(list_ms);
    let (clr_med, clr_min, clr_max) = stats(clear_ms);
    eprintln!(
        "BENCH_50K_10RUNS:\n  set_index_flag (assume-unchanged): median={set_med:.2}ms min={set_min:.2}ms max={set_max:.2}ms\n  list_index_flagged_files:          median={list_med:.2}ms min={list_min:.2}ms max={list_max:.2}ms\n  clear_index_flag (no-assume):      median={clr_med:.2}ms min={clr_min:.2}ms max={clr_max:.2}ms"
    );
}
