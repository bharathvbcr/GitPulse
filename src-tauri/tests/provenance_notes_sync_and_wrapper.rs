// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Regression and acceptance tests for:
//! - Bidirectional Git notes sync (`wl provenance sync fetch|push`, `cat_sort_uniq` merge)
//! - Non-fatal degradation when a remote rejects `refs/notes/gitpulse/*` pushes
//! - Automatic `Waylode-Session` trailer hydration on `cmd_pull`
//! - PATH `git` wrapper in `waylode-hook` recording deterministic session notes on
//!   plain `git commit --no-verify` without modifying commit messages
//! - `cmd_set_repo_config` validation for `waylode.provenanceTrailers` and
//!   `waylode.provenanceNotesSync`
//! - `wl provenance config` CLI subcommand

#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(feature = "gui")]
use std::time::{Duration, Instant};
use waylode_lib::cli::provenance::{parse_provenance, run_provenance};
#[cfg(feature = "gui")]
use waylode_lib::commands::{cmd_pull, cmd_set_repo_config};
use waylode_lib::engine::git_writer::{
    GitWriter, NotesSyncDirection, PROVENANCE_NOTES_SYNC_CONFIG_KEY, PROVENANCE_TRAILERS_CONFIG_KEY,
};
use waylode_lib::engine::provenance::{
    read_session_note, read_verification_note, write_session_note, write_verification_note,
    SessionEpisodeNote, VerificationNote,
};
use waylode_lib::procguard::LockedSpawn;

fn trust_repo(repo: &Path) {
    let path = repo.to_str().expect("repo path is UTF-8");
    let preview = waylode_lib::repository_trust::inspect(path).expect("inspect repo");
    waylode_lib::repository_trust::grant(path, &preview.identity, cfg!(unix))
        .expect("approve repo");
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output_locked()
        .expect("spawn git");
    assert!(
        out.status.success(),
        "git {:?} failed in {}:\nstdout: {}\nstderr: {}",
        args,
        dir.display(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn configure_identity(repo: &Path) {
    git(repo, &["config", "user.name", "Provenance Tester"]);
    git(repo, &["config", "user.email", "provenance@waylode.dev"]);
    git(repo, &["config", "commit.gpgsign", "false"]);
}

fn init_bare_and_two_clones() -> (tempfile::TempDir, PathBuf, PathBuf, PathBuf) {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let tmp = tempfile::Builder::new()
        .prefix("prov-sync-")
        .tempdir()
        .expect("tempdir");
    let bare = tmp.path().join("remote.git");
    std::fs::create_dir_all(&bare).expect("mkdir bare");
    git(&bare, &["init", "--bare", "-q", "-b", "main"]);

    let clone_a = tmp.path().join("clone-a");
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            bare.to_str().unwrap(),
            clone_a.to_str().unwrap(),
        ],
    );
    configure_identity(&clone_a);
    std::fs::write(clone_a.join("README.md"), "base\n").expect("write README");
    git(&clone_a, &["add", "README.md"]);
    git(&clone_a, &["commit", "-q", "-m", "chore: initial commit"]);
    git(&clone_a, &["push", "-q", "-u", "origin", "main"]);

    let clone_b = tmp.path().join("clone-b");
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            bare.to_str().unwrap(),
            clone_b.to_str().unwrap(),
        ],
    );
    configure_identity(&clone_b);

    trust_repo(&clone_a);
    trust_repo(&clone_b);
    (tmp, bare, clone_a, clone_b)
}

fn os(words: &[&str]) -> Vec<OsString> {
    words.iter().map(OsString::from).collect()
}

#[test]
fn wl_provenance_sync_push_and_fetch_transfers_and_merges_concurrent_notes() {
    let (_tmp, _bare, clone_a, clone_b) = init_bare_and_two_clones();
    let a_path = clone_a.to_str().unwrap();
    let b_path = clone_b.to_str().unwrap();

    // Commit 1 on clone_a with both session and verification notes.
    std::fs::write(clone_a.join("a1.txt"), "one\n").expect("write a1");
    git(&clone_a, &["add", "a1.txt"]);
    git(&clone_a, &["commit", "-q", "-m", "feat: commit one"]);
    let sha1 = git(&clone_a, &["rev-parse", "HEAD"]).trim().to_string();
    git(&clone_a, &["push", "-q", "origin", "main"]);

    write_session_note(
        a_path,
        &sha1,
        &SessionEpisodeNote {
            session_id: "sess-a-1".to_string(),
            actor_kind: "claude".to_string(),
            transcript_path: None,
            created_at: 1_700_000_001,
            summary: Some("commit 1".to_string()),
            attribution: Some("recorded".to_string()),
            window_ms: None,
        },
    )
    .expect("write session note on sha1");
    write_verification_note(
        a_path,
        &sha1,
        &VerificationNote {
            verdict: "passed".to_string(),
            verified_at: 1_700_000_002,
            checked_by: "ci-local".to_string(),
            task_id: None,
            details: Some("all checks green".to_string()),
            tree_oid: None,
        },
    )
    .expect("write verification note on sha1");

    // Push notes from clone_a via `wl provenance sync push`.
    let push_cmd = parse_provenance(&os(&["sync", "push", "--repo", a_path, "--json"]))
        .expect("parse sync push");
    assert_eq!(
        run_provenance(push_cmd),
        0,
        "wl provenance sync push must succeed"
    );

    // Pull commit 1 into clone_b and fetch notes via `wl provenance sync fetch`.
    git(&clone_b, &["pull", "-q", "--ff-only", "origin", "main"]);
    let fetch_cmd = parse_provenance(&os(&["sync", "fetch", "--repo", b_path, "--json"]))
        .expect("parse sync fetch");
    assert_eq!(
        run_provenance(fetch_cmd),
        0,
        "wl provenance sync fetch must succeed"
    );

    let b_sess1 = read_session_note(b_path, &sha1)
        .expect("read session note in clone_b")
        .expect("session note must transfer to clone_b");
    assert_eq!(b_sess1.session_id, "sess-a-1");
    assert_eq!(b_sess1.attribution.as_deref(), Some("recorded"));

    let b_ver1 = read_verification_note(b_path, &sha1)
        .expect("read verification note in clone_b")
        .expect("verification note must transfer to clone_b");
    assert_eq!(b_ver1.verdict, "passed");

    // Now create concurrent, non-overlapping notes on clone_a and clone_b.
    std::fs::write(clone_a.join("a2.txt"), "two\n").expect("write a2");
    git(&clone_a, &["add", "a2.txt"]);
    git(&clone_a, &["commit", "-q", "-m", "feat: commit two from a"]);
    let sha_a2 = git(&clone_a, &["rev-parse", "HEAD"]).trim().to_string();
    git(&clone_a, &["push", "-q", "origin", "main"]);
    write_session_note(
        a_path,
        &sha_a2,
        &SessionEpisodeNote {
            session_id: "sess-a-2".to_string(),
            actor_kind: "claude".to_string(),
            transcript_path: None,
            created_at: 1_700_000_010,
            summary: None,
            attribution: Some("recorded".to_string()),
            window_ms: None,
        },
    )
    .expect("write session note on sha_a2");
    let report_a = GitWriter::sync_provenance_notes(a_path, None, NotesSyncDirection::Push)
        .expect("sync push from a");
    assert!(
        report_a.ok,
        "clone_a push report should be ok: {report_a:?}"
    );

    // Clone B creates a commit on a side branch and adds notes WITHOUT fetching A's latest notes first.
    git(&clone_b, &["checkout", "-q", "-b", "side-b"]);
    std::fs::write(clone_b.join("b1.txt"), "three\n").expect("write b1");
    git(&clone_b, &["add", "b1.txt"]);
    git(
        &clone_b,
        &["commit", "-q", "-m", "feat: commit three from b"],
    );
    let sha_b1 = git(&clone_b, &["rev-parse", "HEAD"]).trim().to_string();
    git(&clone_b, &["push", "-q", "origin", "side-b"]);
    write_session_note(
        b_path,
        &sha_b1,
        &SessionEpisodeNote {
            session_id: "sess-b-1".to_string(),
            actor_kind: "codex".to_string(),
            transcript_path: None,
            created_at: 1_700_000_020,
            summary: None,
            attribution: Some("recorded".to_string()),
            window_ms: None,
        },
    )
    .expect("write session note on sha_b1");
    write_verification_note(
        b_path,
        &sha_b1,
        &VerificationNote {
            verdict: "passed".to_string(),
            verified_at: 1_700_000_021,
            checked_by: "ci-b".to_string(),
            task_id: None,
            details: None,
            tree_oid: None,
        },
    )
    .expect("write verification note on sha_b1");

    // Clone B pushes notes — must fetch + cat_sort_uniq merge before pushing so A's notes are preserved.
    let push_b =
        parse_provenance(&os(&["sync", "push", "--repo", b_path])).expect("parse sync push for b");
    assert_eq!(
        run_provenance(push_b),
        0,
        "concurrent sync push from b must succeed"
    );

    // Clone A fetches both branches + notes and verifies ALL notes survive without data loss.
    git(&clone_a, &["fetch", "-q", "origin"]);
    let fetch_a = parse_provenance(&os(&["sync", "fetch", "--repo", a_path]))
        .expect("parse sync fetch for a");
    assert_eq!(run_provenance(fetch_a), 0, "sync fetch on a must succeed");

    assert_eq!(
        read_session_note(a_path, &sha1)
            .unwrap()
            .unwrap()
            .session_id,
        "sess-a-1"
    );
    assert_eq!(
        read_session_note(a_path, &sha_a2)
            .unwrap()
            .unwrap()
            .session_id,
        "sess-a-2"
    );
    assert_eq!(
        read_session_note(a_path, &sha_b1)
            .unwrap()
            .unwrap()
            .session_id,
        "sess-b-1"
    );
    assert_eq!(
        read_verification_note(a_path, &sha_b1)
            .unwrap()
            .unwrap()
            .checked_by,
        "ci-b"
    );
}

#[cfg(unix)]
#[test]
fn notes_rejection_on_remote_does_not_break_normal_branch_push() {
    use std::os::unix::fs::PermissionsExt;

    let (_tmp, bare, clone_a, _clone_b) = init_bare_and_two_clones();
    let a_path = clone_a.to_str().unwrap();

    // Install a pre-receive hook on the bare remote that rejects refs/notes/gitpulse/*.
    let hook_path = bare.join("hooks").join("pre-receive");
    std::fs::write(
        &hook_path,
        "#!/bin/sh\nwhile read oldrev newrev refname; do\n  case \"$refname\" in\n    refs/notes/gitpulse/*)\n      echo \"policy: refs/notes/gitpulse/* rejected\" >&2\n      exit 1\n      ;;\n  esac\ndone\nexit 0\n",
    )
    .expect("write pre-receive hook");
    let mut perms = std::fs::metadata(&hook_path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&hook_path, perms).expect("chmod +x pre-receive");

    // Enable provenanceNotesSync on clone_a.
    GitWriter::set_repo_config_value(a_path, PROVENANCE_NOTES_SYNC_CONFIG_KEY, "true")
        .expect("enable provenanceNotesSync");

    std::fs::write(clone_a.join("feature.txt"), "hello\n").expect("write feature.txt");
    git(&clone_a, &["add", "feature.txt"]);
    git(
        &clone_a,
        &["commit", "-q", "-m", "feat: push with rejected notes"],
    );
    let sha = git(&clone_a, &["rev-parse", "HEAD"]).trim().to_string();
    write_session_note(
        a_path,
        &sha,
        &SessionEpisodeNote {
            session_id: "sess-reject-test".to_string(),
            actor_kind: "claude".to_string(),
            transcript_path: None,
            created_at: 1_700_000_100,
            summary: None,
            attribution: Some("recorded".to_string()),
            window_ms: None,
        },
    )
    .expect("write session note");

    // Normal branch push must STILL succeed and surface a non-fatal warning.
    let output = GitWriter::push(a_path, Some("origin"), Some("main"), false)
        .expect("branch push must succeed even when remote rejects refs/notes/gitpulse/*");
    assert!(
        output.contains("waylode: provenance notes sync warning"),
        "expected non-fatal notes sync warning in push output, got: {output:?}"
    );

    // Confirm the branch commit actually landed on the bare remote.
    let remote_head = git(&bare, &["rev-parse", "refs/heads/main"])
        .trim()
        .to_string();
    assert_eq!(
        remote_head, sha,
        "branch push must have updated remote main"
    );
}

fn verification(verdict: &str, verified_at: i64, details: Option<String>) -> VerificationNote {
    VerificationNote {
        verdict: verdict.to_string(),
        verified_at,
        checked_by: "ci".to_string(),
        task_id: None,
        details,
        tree_oid: None,
    }
}

/// Every version of the notes `remote` holds, history included.
fn notes_on(remote: &Path) -> String {
    git(remote, &["log", "-p", "--format=%H", "--glob=refs/notes/*"])
}

#[test]
fn a_token_in_a_note_keeps_the_notes_back_and_not_the_branch() {
    let (_tmp, bare, clone_a, _clone_b) = init_bare_and_two_clones();
    let a_path = clone_a.to_str().unwrap();
    GitWriter::set_repo_config_value(a_path, PROVENANCE_NOTES_SYNC_CONFIG_KEY, "true")
        .expect("enable provenanceNotesSync");
    git(
        &clone_a,
        &["commit", "-q", "--allow-empty", "-m", "feat: one"],
    );
    let sha = git(&clone_a, &["rev-parse", "HEAD"]).trim().to_string();
    let token = format!("ghp_{}", "aB3dE5gH7jK9mN1pQ3sT5vW7yZ9bC1dE3fG5");
    let leaky = verification("failed", 10, Some(format!("curl -H {token}")));
    write_verification_note(a_path, &sha, &leaky).expect("write note");

    let output = GitWriter::push(a_path, Some("origin"), Some("main"), false)
        .expect("the branch itself is clean");
    assert!(
        output.contains("refs/notes/gitpulse/verification was not sent"),
        "the push must say the notes stayed here"
    );
    assert!(!output.contains(&token), "the warning shows the token");
    assert_eq!(git(&bare, &["rev-parse", "main"]).trim(), sha);
    assert_eq!(git(&bare, &["for-each-ref", "refs/notes"]), "");

    // With the note corrected, what it said before is not sent either.
    write_verification_note(a_path, &sha, &verification("failed", 11, None)).expect("correct it");
    let report = GitWriter::sync_provenance_notes(a_path, None, NotesSyncDirection::Push)
        .expect("sync push");
    assert!(report.ok, "{report:?}");
    let sent = notes_on(&bare);
    assert!(sent.contains("\"verified_at\":11"), "{sent}");
    assert!(!sent.contains(&token), "the replaced note was sent");
    assert_eq!(
        git(&clone_a, &["for-each-ref", "refs/gitpulse/outgoing-notes"]),
        "",
        "nothing is left behind"
    );
}

#[test]
fn a_transcript_path_stays_on_this_computer_and_a_second_sync_sends_nothing() {
    let (_tmp, bare, clone_a, clone_b) = init_bare_and_two_clones();
    let (a_path, b_path) = (clone_a.to_str().unwrap(), clone_b.to_str().unwrap());
    let sha = git(&clone_a, &["rev-parse", "HEAD"]).trim().to_string();
    let note = SessionEpisodeNote {
        session_id: "sess-path".to_string(),
        actor_kind: "claude".to_string(),
        transcript_path: Some("/folder/of/someone/s.jsonl".to_string()),
        created_at: 1_700_000_300,
        summary: Some("work".to_string()),
        attribution: Some("recorded".to_string()),
        window_ms: None,
    };
    write_session_note(a_path, &sha, &note).expect("write session note");
    let sync = |path: &str, direction| {
        let report = GitWriter::sync_provenance_notes(path, None, direction).expect("sync");
        assert!(report.ok, "{report:?}");
        report.refs.iter().any(|outcome| outcome.pushed)
    };
    assert!(sync(a_path, NotesSyncDirection::Push));
    assert!(!notes_on(&bare).contains("someone"), "the path was sent");
    let tip = git(&bare, &["rev-parse", "refs/notes/gitpulse/sessions"]);

    // The next sync merges the shared copy back in: the path is still known
    // here, and there is nothing new to send.
    assert!(!sync(a_path, NotesSyncDirection::Both));
    assert_eq!(
        git(&bare, &["rev-parse", "refs/notes/gitpulse/sessions"]),
        tip
    );
    assert_eq!(read_session_note(a_path, &sha).unwrap(), Some(note));

    sync(b_path, NotesSyncDirection::Fetch);
    let theirs = read_session_note(b_path, &sha).unwrap().expect("shared");
    assert_eq!(theirs.session_id, "sess-path");
    assert_eq!(theirs.summary.as_deref(), Some("work"));
    assert_eq!(theirs.transcript_path, None);
}

#[test]
fn a_fetch_merges_notes_from_the_repositorys_own_remote_only() {
    let (tmp, bare, clone_a, clone_b) = init_bare_and_two_clones();
    let (a_path, b_path) = (clone_a.to_str().unwrap(), clone_b.to_str().unwrap());
    let sha = git(&clone_a, &["rev-parse", "HEAD"]).trim().to_string();
    let fork = tmp.path().join("fork.git");
    git(
        tmp.path(),
        &[
            "clone",
            "-q",
            "--bare",
            bare.to_str().unwrap(),
            fork.to_str().unwrap(),
        ],
    );
    for clone in [&clone_a, &clone_b] {
        git(clone, &["remote", "add", "fork", fork.to_str().unwrap()]);
    }
    write_verification_note(b_path, &sha, &verification("passed", 10, None)).expect("write note");
    GitWriter::sync_provenance_notes(b_path, Some("fork"), NotesSyncDirection::Push)
        .expect("push the note to the fork");
    assert!(notes_on(&fork).contains("passed"));

    GitWriter::set_repo_config_value(a_path, PROVENANCE_NOTES_SYNC_CONFIG_KEY, "true")
        .expect("enable provenanceNotesSync");
    for remote in [None, Some("fork")] {
        GitWriter::fetch(a_path, remote).expect("fetch");
        assert_eq!(
            read_verification_note(a_path, &sha).unwrap(),
            None,
            "a fetch of {remote:?} took the fork's word for a pass"
        );
    }
    GitWriter::sync_provenance_notes(b_path, None, NotesSyncDirection::Push)
        .expect("push the note to origin");
    GitWriter::fetch(a_path, None).expect("fetch");
    assert!(read_verification_note(a_path, &sha).unwrap().is_some());
}

#[cfg(feature = "gui")]
#[test]
fn cmd_pull_hydrates_waylode_session_trailers_into_session_notes() {
    let (_tmp, _bare, clone_a, clone_b) = init_bare_and_two_clones();
    let b_path = clone_b.to_str().unwrap().to_string();

    // Clone A creates a commit carrying Waylode-Session and Waylode-Actor trailers (no notes pushed).
    std::fs::write(clone_a.join("trailer.txt"), "from trailer\n").expect("write trailer.txt");
    git(&clone_a, &["add", "trailer.txt"]);
    git(
        &clone_a,
        &[
            "commit",
            "-q",
            "-m",
            "feat: trailer commit\n\nWaylode-Session: sess-pull-hydrate-42\nWaylode-Actor: codex",
        ],
    );
    let sha = git(&clone_a, &["rev-parse", "HEAD"]).trim().to_string();
    git(&clone_a, &["push", "-q", "origin", "main"]);

    // Pull in clone_b through `cmd_pull` and wait for background hydration.
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");
    rt.block_on(async {
        cmd_pull(
            b_path.clone(),
            Some("origin".to_string()),
            Some("main".to_string()),
            None,
            Some(true),
            None,
        )
        .await
    })
    .expect("cmd_pull should succeed");

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut hydrated = None;
    while Instant::now() < deadline {
        if let Ok(Some(note)) = read_session_note(&b_path, &sha) {
            hydrated = Some(note);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let note = hydrated.expect("cmd_pull must hydrate Waylode-Session trailer into session notes");
    assert_eq!(note.session_id, "sess-pull-hydrate-42");
    assert_eq!(note.actor_kind, "codex");
    assert_eq!(note.attribution.as_deref(), Some("recorded_trailer"));
}

#[cfg(unix)]
#[test]
fn path_git_wrapper_records_session_note_on_plain_git_commit_no_verify_without_altering_message() {
    let (_tmp, _bare, clone_a, _clone_b) = init_bare_and_two_clones();
    let a_path = clone_a.to_str().unwrap();

    let state_dir = tempfile::Builder::new()
        .prefix("git-wrapper-state-")
        .tempdir()
        .expect("state tempdir");
    let hook_bin = PathBuf::from(env!("CARGO_BIN_EXE_waylode-hook"));
    waylode_lib::hooks::git_wrapper::ensure_link(state_dir.path(), &hook_bin)
        .expect("ensure git wrapper symlink");

    let settings = state_dir.path().join("tools.json");
    std::fs::write(&settings, r#"{"version":1,"agent_git_wrapper":true}"#).expect("turn it on");

    let base_path = std::env::var_os("PATH").unwrap_or_default();
    let launch_env =
        waylode_lib::hooks::git_wrapper::launch_env(Some(state_dir.path()), Some(&base_path), true);
    let wrapped_path = launch_env
        .iter()
        .find(|(k, _)| *k == "PATH")
        .and_then(|(_, v)| v.clone())
        .expect("PATH entry from git_wrapper::launch_env");
    let wrapper_bin = launch_env
        .iter()
        .find(|(k, _)| *k == waylode_lib::hooks::git_wrapper::BIN_ENV)
        .and_then(|(_, v)| v.clone())
        .expect("BIN_ENV entry from git_wrapper::launch_env");

    // 1. Plain `git commit --no-verify` under WAYLODE_SESSION_ID writes a recorded note
    //    without altering the commit message byte for byte.
    std::fs::write(clone_a.join("wip.txt"), "checkpoint\n").expect("write wip.txt");
    git(&clone_a, &["add", "wip.txt"]);
    let msg = "wip: quick checkpoint";
    let out = Command::new("git")
        .current_dir(&clone_a)
        .args(["commit", "--no-verify", "-m", msg])
        .env("PATH", &wrapped_path)
        .env(waylode_lib::tool_config::TOOL_CONFIG_ENV, &settings)
        .env(waylode_lib::hooks::git_wrapper::BIN_ENV, &wrapper_bin)
        .env(waylode_lib::alerts::bridge::SESSION_ENV, "sess-wrapper-99")
        .env(waylode_lib::hooks::AGENT_KIND_ENV, "claude")
        .env_remove(waylode_lib::hooks::git_wrapper::ACTIVE_ENV)
        .output_locked()
        .expect("spawn wrapped git commit");
    assert!(
        out.status.success(),
        "wrapped git commit --no-verify failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let sha = git(&clone_a, &["rev-parse", "HEAD"]).trim().to_string();
    let actual_msg = git(&clone_a, &["log", "-1", "--pretty=tformat:%B"]);
    assert_eq!(
        actual_msg,
        format!("{msg}\n\n"),
        "wrapper must not modify commit message"
    );
    assert!(
        !actual_msg.contains("Waylode-Session"),
        "wrapper must not inject commit trailers when waylode.provenanceTrailers is disabled"
    );

    let note = read_session_note(a_path, &sha)
        .expect("read session note")
        .expect("wrapped git commit --no-verify must write a recorded session note");
    assert_eq!(note.session_id, "sess-wrapper-99");
    assert_eq!(note.actor_kind, "claude");
    assert_eq!(note.attribution.as_deref(), Some("recorded"));
    assert_eq!(note.window_ms, None);

    // 2. Bypass when WAYLODE_SESSION_ID is absent: no note written.
    std::fs::write(clone_a.join("untracked-sess.txt"), "plain\n").expect("write file");
    git(&clone_a, &["add", "untracked-sess.txt"]);
    let out_no_sess = Command::new("git")
        .current_dir(&clone_a)
        .args(["commit", "--no-verify", "-m", "chore: no session"])
        .env("PATH", &wrapped_path)
        .env(waylode_lib::tool_config::TOOL_CONFIG_ENV, &settings)
        .env(waylode_lib::hooks::git_wrapper::BIN_ENV, &wrapper_bin)
        .env_remove(waylode_lib::alerts::bridge::SESSION_ENV)
        .env_remove(waylode_lib::alerts::bridge::LEGACY_SESSION_ENV)
        .env_remove(waylode_lib::hooks::git_wrapper::ACTIVE_ENV)
        .output_locked()
        .expect("spawn wrapped git commit without session");
    assert!(out_no_sess.status.success());
    let sha_no_sess = git(&clone_a, &["rev-parse", "HEAD"]).trim().to_string();
    assert_eq!(
        read_session_note(a_path, &sha_no_sess).expect("read note"),
        None,
        "commit without WAYLODE_SESSION_ID must bypass wrapper interception"
    );

    // 3. Bypass when nested (WAYLODE_GIT_WRAPPER_ACTIVE=1): no note written.
    std::fs::write(clone_a.join("nested.txt"), "nested\n").expect("write nested.txt");
    git(&clone_a, &["add", "nested.txt"]);
    let out_nested = Command::new("git")
        .current_dir(&clone_a)
        .args(["commit", "--no-verify", "-m", "chore: nested"])
        .env("PATH", &wrapped_path)
        .env(waylode_lib::tool_config::TOOL_CONFIG_ENV, &settings)
        .env(waylode_lib::hooks::git_wrapper::BIN_ENV, &wrapper_bin)
        .env(waylode_lib::alerts::bridge::SESSION_ENV, "sess-wrapper-99")
        .env(waylode_lib::hooks::git_wrapper::ACTIVE_ENV, "1")
        .output_locked()
        .expect("spawn nested wrapped git commit");
    assert!(out_nested.status.success());
    let sha_nested = git(&clone_a, &["rev-parse", "HEAD"]).trim().to_string();
    assert_eq!(
        read_session_note(a_path, &sha_nested).expect("read note"),
        None,
        "nested git commit must bypass wrapper interception"
    );

    let commit_in_terminal = |file: &str| {
        std::fs::write(clone_a.join(file), "text\n").expect("write file");
        git(&clone_a, &["add", file]);
        let out = Command::new("git")
            .current_dir(&clone_a)
            .args(["commit", "-q", "-m", file])
            .env("PATH", &wrapped_path)
            .env(waylode_lib::tool_config::TOOL_CONFIG_ENV, &settings)
            .env(waylode_lib::hooks::git_wrapper::BIN_ENV, &wrapper_bin)
            .env(waylode_lib::alerts::bridge::SESSION_ENV, "sess-wrapper-99")
            .env_remove(waylode_lib::hooks::git_wrapper::ACTIVE_ENV)
            .output_locked()
            .expect("spawn wrapped git commit");
        assert!(out.status.success(), "{file}: {out:?}");
        let sha = git(&clone_a, &["rev-parse", "HEAD"]).trim().to_string();
        let note = read_session_note(a_path, &sha).expect("read note");
        (note, String::from_utf8_lossy(&out.stderr).into_owned())
    };

    // 4. A repository another process keeps busy costs the note, not a minute
    //    of the agent's time: the commit is already done.
    {
        let root = clone_a.canonicalize().expect("canonical clone");
        let lock = waylode_lib::engine::git_writer::repo_mutation_lock(&root);
        let _busy = lock.lock().expect("hold the repository lock");
        let started = std::time::Instant::now();
        let (note, said) = commit_in_terminal("busy.txt");
        assert_eq!(note, None, "nothing is written without the lock");
        assert!(said.contains("session note was not written"), "{said}");
        assert!(
            started.elapsed() < std::time::Duration::from_secs(30),
            "the commit waited {:?} for the lock",
            started.elapsed()
        );
    }

    // 5. Off, and off by default, also for a terminal opened while it was on.
    for off in [
        r#"{"version":1,"agent_git_wrapper":false}"#,
        r#"{"version":1}"#,
    ] {
        std::fs::write(&settings, off).expect("turn it off");
        let (note, _) = commit_in_terminal(&format!("off-{}.txt", off.len()));
        assert_eq!(note, None, "a note was written with {off}");
    }
}

#[cfg(feature = "gui")]
#[test]
fn cmd_set_repo_config_accepts_provenance_keys_and_rejects_invalid_values() {
    let (_tmp, _bare, clone_a, _clone_b) = init_bare_and_two_clones();
    let a_path = clone_a.to_str().unwrap().to_string();
    let rt = tokio::runtime::Runtime::new().expect("tokio runtime");

    for key in [
        PROVENANCE_TRAILERS_CONFIG_KEY,
        PROVENANCE_NOTES_SYNC_CONFIG_KEY,
    ] {
        for valid in ["true", "false"] {
            rt.block_on(async {
                cmd_set_repo_config(a_path.clone(), key.to_string(), valid.to_string()).await
            })
            .unwrap_or_else(|e| panic!("cmd_set_repo_config({key}={valid}) failed: {e:?}"));
        }

        for invalid in ["yes", "maybe", "", "1", "0"] {
            let res = rt.block_on(async {
                cmd_set_repo_config(a_path.clone(), key.to_string(), invalid.to_string()).await
            });
            assert!(
                res.is_err(),
                "cmd_set_repo_config({key}={invalid}) must be rejected"
            );
        }
    }
}

#[test]
fn repo_config_validation_and_wl_provenance_config_accept_provenance_keys() {
    let (_tmp, _bare, clone_a, _clone_b) = init_bare_and_two_clones();
    let a_path = clone_a.to_str().unwrap().to_string();

    for key in [
        PROVENANCE_TRAILERS_CONFIG_KEY,
        PROVENANCE_NOTES_SYNC_CONFIG_KEY,
    ] {
        for valid in ["true", "false"] {
            GitWriter::set_repo_config_value(&a_path, key, valid)
                .unwrap_or_else(|e| panic!("set_repo_config_value({key}={valid}) failed: {e:?}"));
        }
        for invalid in ["yes", "maybe", "", "1", "0"] {
            assert!(
                GitWriter::set_repo_config_value(&a_path, key, invalid).is_err(),
                "set_repo_config_value({key}={invalid}) must be rejected"
            );
        }
    }

    // Verify `wl provenance config` CLI toggles both keys cleanly.
    let cfg_cmd = parse_provenance(&os(&[
        "config",
        "--trailers",
        "true",
        "--notes-sync",
        "true",
        "--repo",
        &a_path,
        "--json",
    ]))
    .expect("parse provenance config");
    assert_eq!(run_provenance(cfg_cmd), 0);

    let cfg = GitWriter::provenance_config(&a_path).expect("read provenance_config");
    assert!(cfg.provenance_trailers);
    assert!(cfg.provenance_notes_sync);
}
