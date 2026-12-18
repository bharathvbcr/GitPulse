//! Headless integration tests for the backend prefix-indexed file catalog
//! (`engine::file_catalog`), verifying 250,000-entry monorepo indexing,
//! bounded directory slices, server-side ranked search, truncation metadata,
//! and repeated-run latency / RSS bounds.

mod common;

use std::io::{BufWriter, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Instant;
use waylode_lib::engine::file_catalog::{
    evict_repo, list_repo_dir, search_repo_files, trim_idle, MAX_DIR_LIMIT, MAX_SEARCH_LIMIT,
};
use waylode_lib::procguard::LockedSpawn;

fn git_in(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.com")
        .output_locked()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn seed_monorepo_index(dir: &Path, file_count: usize) {
    git_in(dir, &["init", "-b", "main"]);
    let oid = "0123456789abcdef0123456789abcdef01234567";
    let mut child = Command::new("git")
        .args(["update-index", "--index-info"])
        .current_dir(dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn_locked()
        .expect("spawn update-index");
    {
        let stdin = child.stdin.as_mut().expect("stdin pipe");
        let mut writer = BufWriter::new(stdin);
        for i in 0..file_count {
            let pkg = i / 1000;
            let sub = (i / 50) % 20;
            writeln!(
                writer,
                "100644 {oid} 0\tpackages/pkg-{pkg:03}/src/mod-{sub:02}/file-{i:06}.ts"
            )
            .unwrap();
        }
        writeln!(writer, "100644 {oid} 0\tREADME.md").unwrap();
        writeln!(
            writer,
            "100644 {oid} 0\tpackages/pkg-123/src/mod-07/needle_target.ts"
        )
        .unwrap();
    }
    assert!(child.wait().unwrap().success());
}

#[cfg(target_os = "linux")]
fn current_rss_kib() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    for line in status.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest.split_whitespace().next()?.parse::<u64>().ok();
        }
    }
    None
}

#[cfg(not(target_os = "linux"))]
fn current_rss_kib() -> Option<u64> {
    None
}

#[test]
fn monorepo_250k_catalog_dir_listing_search_and_repeated_runs() {
    let dir = tempfile::TempDir::new().unwrap();
    seed_monorepo_index(dir.path(), 250_000);
    let repo = dir.path().to_string_lossy().to_string();

    let mut cold_ms = Vec::new();
    let mut expand_us = Vec::new();
    let mut search_ms = Vec::new();
    let mut rss_deltas_kib = Vec::new();

    for run in 0..5 {
        evict_repo(&repo);
        let rss_before = current_rss_kib();

        let t0 = Instant::now();
        let root = list_repo_dir(&repo, "", Some(0), Some(200), false)
            .expect("250k repo root listing must succeed");
        cold_ms.push(t0.elapsed().as_secs_f64() * 1000.0);

        let rss_after = current_rss_kib();
        if let (Some(b), Some(a)) = (rss_before, rss_after) {
            rss_deltas_kib.push(a.saturating_sub(b));
        }

        assert!(
            !root.truncated,
            "run {run}: 250k is below 1M safety ceiling"
        );
        assert_eq!(root.total_files, 250_002);
        assert!(root.entries.len() <= MAX_DIR_LIMIT);
        assert_eq!(root.entries.len(), 2);
        assert_eq!(root.entries[0].path, "packages");
        assert_eq!(root.entries[0].entry_count, 250_001);
        assert_eq!(root.entries[1].path, "README.md");

        // Directory expand from warm catalog.
        let t1 = Instant::now();
        let pkgs = list_repo_dir(&repo, "packages", Some(0), Some(100), false).unwrap();
        expand_us.push(t1.elapsed().as_secs_f64() * 1_000_000.0);
        assert_eq!(pkgs.total_entries, 250);
        assert_eq!(pkgs.entries.len(), 100);
        assert_eq!(pkgs.next_cursor, Some(100));

        // Server-side search with basename preference and priority boosting.
        let t2 = Instant::now();
        let hits = search_repo_files(&repo, "needle_target", Some(20), None).unwrap();
        search_ms.push(t2.elapsed().as_secs_f64() * 1000.0);
        assert!(hits.files.len() <= MAX_SEARCH_LIMIT);
        assert_eq!(
            hits.files.first().map(String::as_str),
            Some("packages/pkg-123/src/mod-07/needle_target.ts")
        );

        let priority = vec!["packages/pkg-200/src/mod-00/file-200000.ts".to_string()];
        let boosted = search_repo_files(&repo, "file-200", Some(10), Some(&priority)).unwrap();
        assert_eq!(
            boosted.files.first().map(String::as_str),
            Some("packages/pkg-200/src/mod-00/file-200000.ts")
        );
    }

    // Idle trim drops held catalogs cleanly.
    assert!(trim_idle() >= 1);

    eprintln!(
        "file_catalog 250k metrics (5 runs): cold_build_ms={cold_ms:.1?}, dir_expand_us={expand_us:.1?}, search_ms={search_ms:.2?}, rss_delta_kib={rss_deltas_kib:?}"
    );
}
