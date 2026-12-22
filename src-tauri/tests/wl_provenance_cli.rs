// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Integration tests for headless `wl provenance`, `wl provenance hydrate`,
//! `wl landed`, and trailer hydration across fetched/cloned repositories.

mod common;

use serde_json::Value;
use std::path::Path;
use std::process::Command;
use tempfile::tempdir;
use waylode_lib::engine::git_writer::GitWriter;
use waylode_lib::engine::provenance::{
    read_session_note, write_session_note, write_verification_note, SessionEpisodeNote,
    VerificationNote,
};
use waylode_lib::procguard::LockedSpawn;

fn wl_bin() -> &'static str {
    env!("CARGO_BIN_EXE_wl")
}

fn git_stdout(cwd: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed: {}",
        args,
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn run_wl(args: &[&str]) -> std::process::Output {
    let logs = tempdir().expect("log dir");
    Command::new(wl_bin())
        .args(args)
        .env(waylode_lib::logging::LOG_DIR_ENV, logs.path())
        .output_locked()
        .expect("spawn wl")
}

#[test]
fn wl_provenance_hydrate_and_landed_emit_valid_json() {
    common::unmetered_spawns();
    let dir = tempdir().expect("tempdir");
    let repo = dir.path();

    common::run_git(repo, &["init", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "one\n").unwrap();
    common::run_git(repo, &["add", "a.txt"]);
    common::run_git(
        repo,
        &[
            "commit",
            "-m",
            "feat: recorded session commit\n\nWaylode-Session: trailer-should-not-overwrite\nWaylode-Actor: codex",
        ],
    );
    let recorded_sha = git_stdout(repo, &["rev-parse", "HEAD"]);
    write_session_note(
        repo.to_str().unwrap(),
        &recorded_sha,
        &SessionEpisodeNote {
            session_id: "recorded-owner".to_string(),
            actor_kind: "claude-code".to_string(),
            transcript_path: Some("~/.claude/projects/repo/recorded-owner.jsonl".to_string()),
            created_at: 1_788_000_000,
            summary: Some("original recorded note".to_string()),
            attribution: Some("recorded".to_string()),
            window_ms: None,
        },
    )
    .expect("write recorded session note");

    // Second commit: verified + trailer-only (no session note yet).
    std::fs::write(repo.join("b.txt"), "two\n").unwrap();
    common::run_git(repo, &["add", "b.txt"]);
    common::run_git(
        repo,
        &[
            "commit",
            "-m",
            "feat: trailer-backed verified commit\n\nWaylode-Session: ses_94a1f\nWaylode-Actor: claude-code",
        ],
    );
    let trailer_sha = git_stdout(repo, &["rev-parse", "HEAD"]);
    write_verification_note(
        repo.to_str().unwrap(),
        &trailer_sha,
        &VerificationNote {
            verdict: "passed".to_string(),
            verified_at: 1_788_000_100,
            checked_by: "land-queue".to_string(),
            task_id: None,
            details: None,
            tree_oid: None,
        },
    )
    .expect("write verification note");

    let repo_str = repo.to_str().unwrap();

    // 1. `wl provenance <commit> --json`
    let prov = run_wl(&[
        "provenance",
        &trailer_sha,
        "--base",
        "main",
        "--repo",
        repo_str,
        "--json",
    ]);
    assert_eq!(
        prov.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&prov.stderr)
    );
    let prov_json: Value =
        serde_json::from_slice(&prov.stdout).expect("wl provenance --json must emit valid JSON");
    assert_eq!(prov_json["commit_sha"], trailer_sha);
    assert_eq!(prov_json["verified"], true);
    assert_eq!(prov_json["distance"], 0);
    assert_eq!(prov_json["session"]["session_id"], "ses_94a1f");
    assert_eq!(prov_json["session"]["actor_kind"], "claude-code");
    assert_eq!(prov_json["session"]["attribution"], "recorded_trailer");

    // 2. `wl provenance hydrate --json`
    let hyd = run_wl(&[
        "provenance",
        "hydrate",
        "--max-commits",
        "50",
        "--repo",
        repo_str,
        "--json",
    ]);
    assert_eq!(
        hyd.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&hyd.stderr)
    );
    let hyd_json: Value = serde_json::from_slice(&hyd.stdout)
        .expect("wl provenance hydrate --json must emit valid JSON");
    assert_eq!(hyd_json["scanned"], 2);
    assert_eq!(hyd_json["hydrated"], 1);
    assert_eq!(hyd_json["skippedExisting"], 1);
    assert_eq!(hyd_json["truncated"], false);

    // Existing recorded note must not be overwritten.
    let kept = read_session_note(repo_str, &recorded_sha)
        .unwrap()
        .expect("recorded note remains");
    assert_eq!(kept.session_id, "recorded-owner");
    assert_eq!(kept.attribution.as_deref(), Some("recorded"));

    // Trailer commit now has a local note with recorded_trailer attribution.
    let materialized = read_session_note(repo_str, &trailer_sha)
        .unwrap()
        .expect("hydrated note exists");
    assert_eq!(materialized.session_id, "ses_94a1f");
    assert_eq!(materialized.actor_kind, "claude-code");
    assert_eq!(
        materialized.attribution.as_deref(),
        Some("recorded_trailer")
    );

    // 3. `wl landed <commit> --json`
    let landed = run_wl(&[
        "landed",
        &trailer_sha,
        "--base",
        "main",
        "--repo",
        repo_str,
        "--json",
    ]);
    assert_eq!(
        landed.status.code(),
        Some(0),
        "stderr: {}",
        String::from_utf8_lossy(&landed.stderr)
    );
    let landed_json: Value =
        serde_json::from_slice(&landed.stdout).expect("wl landed --json must emit valid JSON");
    assert_eq!(landed_json["commit"], trailer_sha);
    assert_eq!(landed_json["landed"], true);
    assert_eq!(landed_json["via"], "ff");
}

#[test]
fn wl_provenance_and_landed_exit_two_on_invalid_args_and_untrusted_repo() {
    common::unmetered_spawns();

    // Invalid arguments -> exit code 2.
    assert_eq!(run_wl(&["provenance"]).status.code(), Some(2));
    assert_eq!(
        run_wl(&["provenance", "hydrate", "--max-commits", "0"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(run_wl(&["landed"]).status.code(), Some(2));
    assert_eq!(
        run_wl(&["landed", "HEAD", "--unknown-flag"]).status.code(),
        Some(2)
    );

    // Untrusted repository (carries an active core.fsmonitor hook without trust grant) -> exit code 2.
    let dir = tempdir().expect("tempdir");
    let untrusted = dir.path();
    let init = Command::new("git")
        .args(["init", "-b", "main"])
        .current_dir(untrusted)
        .output_locked()
        .expect("git init");
    assert!(init.status.success());
    let cfg = Command::new("git")
        .args(["config", "--local", "core.fsmonitor", "./watch-hook"])
        .current_dir(untrusted)
        .output_locked()
        .expect("git config");
    assert!(cfg.status.success());

    let untrusted_str = untrusted.to_str().unwrap();
    assert_eq!(
        run_wl(&["provenance", "HEAD", "--repo", untrusted_str, "--json"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        run_wl(&["provenance", "hydrate", "--repo", untrusted_str, "--json"])
            .status
            .code(),
        Some(2)
    );
    assert_eq!(
        run_wl(&["landed", "HEAD", "--repo", untrusted_str, "--json"])
            .status
            .code(),
        Some(2)
    );
}

#[test]
fn fetched_clone_hydrates_trailer_sessions_without_overwriting_recorded_notes() {
    common::unmetered_spawns();
    let dir = tempdir().expect("tempdir");
    let origin = dir.path().join("origin.git");
    let seed = dir.path().join("seed");
    let clone_dir = dir.path().join("clone");
    std::fs::create_dir_all(&origin).unwrap();
    std::fs::create_dir_all(&seed).unwrap();

    common::run_git(&origin, &["init", "--bare", "-b", "main"]);
    common::run_git(&seed, &["init", "-b", "main"]);
    common::run_git(
        &seed,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );

    // Initial commit pushed to origin.
    std::fs::write(seed.join("init.txt"), "v1\n").unwrap();
    common::run_git(&seed, &["add", "init.txt"]);
    common::run_git(
        &seed,
        &[
            "commit",
            "-m",
            "chore: init\n\nWaylode-Session: init-trailer\nWaylode-Actor: gemini",
        ],
    );
    let init_sha = git_stdout(&seed, &["rev-parse", "HEAD"]);
    common::run_git(&seed, &["push", "-u", "origin", "main"]);

    // Clone locally and trust it.
    let clone_out = Command::new("git")
        .args([
            "clone",
            origin.to_str().unwrap(),
            clone_dir.to_str().unwrap(),
        ])
        .output_locked()
        .expect("git clone");
    assert!(clone_out.status.success());
    common::trust_repo(&clone_dir);

    // Record a local note on init_sha that must never be overwritten.
    write_session_note(
        clone_dir.to_str().unwrap(),
        &init_sha,
        &SessionEpisodeNote {
            session_id: "local-recorded".to_string(),
            actor_kind: "claude-code".to_string(),
            transcript_path: None,
            created_at: 1_788_000_000,
            summary: Some("keep me".to_string()),
            attribution: Some("recorded".to_string()),
            window_ms: None,
        },
    )
    .expect("write local recorded note");

    // Push a second trailer-tagged commit to origin, then fetch in clone.
    std::fs::write(seed.join("fetched.txt"), "v2\n").unwrap();
    common::run_git(&seed, &["add", "fetched.txt"]);
    common::run_git(
        &seed,
        &[
            "commit",
            "-m",
            "feat: fetched agent commit\n\nWaylode-Session: ses_fetch_1\nWaylode-Actor: claude-code",
        ],
    );
    let fetched_sha = git_stdout(&seed, &["rev-parse", "HEAD"]);
    common::run_git(&seed, &["push", "origin", "main"]);

    GitWriter::fetch(clone_dir.to_str().unwrap(), Some("origin")).expect("fetch origin");
    let report = GitWriter::hydrate_trailer_session_notes(clone_dir.to_str().unwrap(), Some(50))
        .expect("hydrate after fetch");
    assert_eq!(report.scanned, 2);
    assert_eq!(report.hydrated, 1);
    assert_eq!(report.skipped_existing, 1);

    let kept = read_session_note(clone_dir.to_str().unwrap(), &init_sha)
        .unwrap()
        .expect("recorded note preserved");
    assert_eq!(kept.session_id, "local-recorded");
    assert_eq!(kept.attribution.as_deref(), Some("recorded"));

    let hydrated = read_session_note(clone_dir.to_str().unwrap(), &fetched_sha)
        .unwrap()
        .expect("fetched trailer commit hydrated");
    assert_eq!(hydrated.session_id, "ses_fetch_1");
    assert_eq!(hydrated.actor_kind, "claude-code");
    assert_eq!(hydrated.attribution.as_deref(), Some("recorded_trailer"));
}
