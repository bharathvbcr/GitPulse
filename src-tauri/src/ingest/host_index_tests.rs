//! End-to-end tests for the host transcript index and cross-repo dispatcher.

use std::sync::atomic::Ordering;

use super::*;
use crate::test_support::git_in;

fn with_isolated_host<T>(
    claude_root: &std::path::Path,
    codex_root: Option<&std::path::Path>,
    index_path: &std::path::Path,
    f: impl FnOnce() -> T,
) -> T {
    let serial = crate::test_support::env::env_serial();
    let mut env =
        crate::test_support::env::bind_env(&serial).set("GITPULSE_TRANSCRIPT_ROOT", claude_root);
    env = match codex_root {
        Some(path) => env.set(codex::ROOT_ENV, path),
        None => env.remove(codex::ROOT_ENV),
    };
    let _env = env;
    let _idx = host_index::test_index_path::set(index_path.to_path_buf());
    pass::invalidate_host_scan_cache();
    let out = f();
    pass::invalidate_host_scan_cache();
    out
}

fn make_git_repo(name: &str) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().unwrap();
    let repo_dir = dir.path().join(name);
    std::fs::create_dir_all(&repo_dir).unwrap();
    let canon = repo_dir.canonicalize().unwrap();
    git_in(&canon, &["init", "-b", "main"]);
    std::fs::write(canon.join("README.md"), "seed\n").unwrap();
    git_in(&canon, &["add", "README.md"]);
    git_in(&canon, &["commit", "-m", "seed"]);
    let path = crate::test_support::canonical_slash_path(&canon)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    (dir, path)
}

fn claude_edit(cwd: &str, session: &str, second: u32, file: &str) -> String {
    serde_json::json!({
        "type": "assistant",
        "sessionId": session,
        "timestamp": format!("2026-09-01T12:00:{second:02}.000Z"),
        "version": "2.1.241",
        "cwd": cwd,
        "message": { "content": [
            { "type": "tool_use", "name": "Edit", "input": { "file_path": file } }
        ]}
    })
    .to_string()
}

fn claude_bash(cwd: &str, session: &str, second: u32, command: &str) -> String {
    serde_json::json!({
        "type": "assistant",
        "sessionId": session,
        "timestamp": format!("2026-09-01T12:00:{second:02}.000Z"),
        "version": "2.1.241",
        "cwd": cwd,
        "message": { "content": [
            { "type": "tool_use", "name": "Bash", "input": { "command": command } }
        ]}
    })
    .to_string()
}

fn codex_session_meta(thread: &str, cwd: &str, version: &str) -> String {
    serde_json::json!({
        "timestamp": "2026-09-01T12:00:00.000Z",
        "ordinal": 0,
        "type": "session_meta",
        "payload": {
            "id": thread,
            "timestamp": "2026-09-01T12:00:00.000Z",
            "cwd": cwd,
            "originator": "codex_sdk_ts",
            "cli_version": version,
        }
    })
    .to_string()
}

fn codex_run(second: u32, cmd: &str, workdir: &str) -> String {
    serde_json::json!({
        "timestamp": format!("2026-09-01T12:00:{second:02}.000Z"),
        "ordinal": second,
        "type": "response_item",
        "payload": {
            "type": "function_call",
            "name": "exec_command",
            "call_id": format!("call_{second}"),
            "arguments": serde_json::json!({
                "cmd": cmd,
                "workdir": workdir,
                "yield_time_ms": 1000,
            }).to_string(),
        }
    })
    .to_string()
}

fn write_lines(path: &std::path::Path, lines: &[String]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, lines.join("\n") + "\n").unwrap();
}

fn append_lines(path: &std::path::Path, lines: &[String]) {
    use std::io::Write;
    let mut file = std::fs::File::options().append(true).open(path).unwrap();
    writeln!(file, "{}", lines.join("\n")).unwrap();
}

fn cursor_count(repo: &str) -> i64 {
    let path = ledger::ledger_path(repo);
    if !path.exists() {
        return 0;
    }
    let conn =
        rusqlite::Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
            .unwrap();
    conn.query_row("SELECT COUNT(*) FROM transcript_cursors", [], |r| r.get(0))
        .unwrap()
}

fn transcript_event_count(repo: &str) -> usize {
    let path = ledger::ledger_path(repo);
    if !path.exists() {
        return 0;
    }
    ledger::tail(repo, 0, 5000)
        .unwrap()
        .into_iter()
        .filter(|e| transcript::ACTIONS.contains(&e.action.as_str()))
        .count()
}

#[test]
fn multi_repo_host_cycle_walks_once_and_leaves_idle_repos_untouched() {
    let (_d1, repo_active) = make_git_repo("active");
    let (_d2, repo_idle_a) = make_git_repo("idle_a");
    let (_d3, repo_idle_b) = make_git_repo("idle_b");
    let claude = tempfile::tempdir().unwrap();
    let idx_dir = tempfile::tempdir().unwrap();
    let idx_path = idx_dir.path().join("transcript_index.sqlite");

    write_lines(
        &claude.path().join("slug/session.jsonl"),
        &[claude_edit(
            &repo_active,
            "S-1",
            1,
            &format!("{repo_active}/src/lib.rs"),
        )],
    );

    with_isolated_host(claude.path(), None, &idx_path, || {
        let scans_before = pass::GLOBAL_HOST_SCANS.load(Ordering::Relaxed);
        let cycle = scan_host_transcripts().expect("host cycle");
        assert_eq!(
            pass::GLOBAL_HOST_SCANS.load(Ordering::Relaxed) - scans_before,
            1,
            "global roots must be scanned once per cycle"
        );

        let r_active = catch_up_into_with_host(&repo_active, &repo_active, Some(&cycle));
        let r_idle_a = catch_up_into_with_host(&repo_idle_a, &repo_idle_a, Some(&cycle));
        let r_idle_b = catch_up_into_with_host(&repo_idle_b, &repo_idle_b, Some(&cycle));

        assert_eq!(
            pass::GLOBAL_HOST_SCANS.load(Ordering::Relaxed) - scans_before,
            1,
            "dispatching to 3 repos must not trigger additional global root walks"
        );
        assert!(r_active.error.is_empty(), "{r_active:?}");
        assert!(r_idle_a.error.is_empty(), "{r_idle_a:?}");
        assert!(r_idle_b.error.is_empty(), "{r_idle_b:?}");
    });

    assert_eq!(transcript_event_count(&repo_active), 1);
    assert_eq!(transcript_event_count(&repo_idle_a), 0);
    assert_eq!(transcript_event_count(&repo_idle_b), 0);
    assert_eq!(cursor_count(&repo_active), 1);
    assert_eq!(
        cursor_count(&repo_idle_a),
        0,
        "idle repo A must receive zero transcript_cursors writes"
    );
    assert_eq!(
        cursor_count(&repo_idle_b),
        0,
        "idle repo B must receive zero transcript_cursors writes"
    );
}

#[test]
fn opening_five_repos_in_sequence_parses_appended_bytes_once() {
    let (_d1, r1) = make_git_repo("seq1");
    let (_d2, r2) = make_git_repo("seq2");
    let (_d3, r3) = make_git_repo("seq3");
    let (_d4, r4) = make_git_repo("seq4");
    let (_d5, r5) = make_git_repo("seq5");
    let claude = tempfile::tempdir().unwrap();
    let idx_dir = tempfile::tempdir().unwrap();
    let idx_path = idx_dir.path().join("transcript_index.sqlite");

    let transcript_path = claude.path().join("slug/shared.jsonl");
    write_lines(
        &transcript_path,
        &[
            claude_edit(&r1, "S-seq", 1, &format!("{r1}/a.rs")),
            claude_edit(&r3, "S-seq", 2, &format!("{r3}/b.rs")),
        ],
    );
    let expected_len = std::fs::metadata(&transcript_path).unwrap().len();

    with_isolated_host(claude.path(), None, &idx_path, || {
        let gate = flight::Gate::new(flight::INTERVALS);
        let scans_before = pass::GLOBAL_HOST_SCANS.load(Ordering::Relaxed);
        let bytes_before = pass::GLOBAL_BYTES_PARSED.load(Ordering::Relaxed);

        let out1 = catch_up_through(&gate, &r1);
        let out2 = catch_up_through(&gate, &r2);
        let out3 = catch_up_through(&gate, &r3);
        let out4 = catch_up_through(&gate, &r4);
        let out5 = catch_up_through(&gate, &r5);

        let scans_delta = pass::GLOBAL_HOST_SCANS.load(Ordering::Relaxed) - scans_before;
        let bytes_delta = pass::GLOBAL_BYTES_PARSED.load(Ordering::Relaxed) - bytes_before;

        assert_eq!(
            scans_delta, 1,
            "opening 5 repos in sequence must walk global roots once"
        );
        assert_eq!(
            bytes_delta, expected_len,
            "newly appended transcript bytes must be parsed once across all 5 repos"
        );
        assert!(out1.error.is_empty(), "{out1:?}");
        assert!(out2.error.is_empty(), "{out2:?}");
        assert!(out3.error.is_empty(), "{out3:?}");
        assert!(out4.error.is_empty(), "{out4:?}");
        assert!(out5.error.is_empty(), "{out5:?}");
    });

    assert_eq!(transcript_event_count(&r1), 1);
    assert_eq!(transcript_event_count(&r2), 0);
    assert_eq!(transcript_event_count(&r3), 1);
    assert_eq!(transcript_event_count(&r4), 0);
    assert_eq!(transcript_event_count(&r5), 0);
    assert_eq!(cursor_count(&r2), 0);
    assert_eq!(cursor_count(&r4), 0);
    assert_eq!(cursor_count(&r5), 0);
}

#[test]
fn incremental_codex_resume_restores_state_without_recover_or_resume_budget() {
    let (_d, repo) = make_git_repo("codex_resume");
    let claude = tempfile::tempdir().unwrap();
    let codex_dir = tempfile::tempdir().unwrap();
    let idx_dir = tempfile::tempdir().unwrap();
    let idx_path = idx_dir.path().join("transcript_index.sqlite");

    let rollout = codex_dir
        .path()
        .join("2026/09/01/rollout-2026-09-01T12-00-00-T-const.jsonl");
    write_lines(
        &rollout,
        &[
            codex_session_meta("T-const", &repo, "0.149.1"),
            codex_run(1, "cargo check", &repo),
        ],
    );

    with_isolated_host(claude.path(), Some(codex_dir.path()), &idx_path, || {
        let first = catch_up_into_bounded(&repo, &repo, None);
        assert!(first.error.is_empty(), "{first:?}");
        assert_eq!(transcript_event_count(&repo), 1);

        // Append a second command to the same rollout.
        append_lines(&rollout, &[codex_run(2, "cargo test", &repo)]);

        // Set RESUME_BUDGET to 0 bytes: if CodexParser::recover were needed,
        // this pass would defer/truncate and record 0 rows.
        let prev_budget = pass::RESUME_BUDGET.with(|b| b.replace(Some(0)));
        let recovers_before = codex::CODEX_RECOVER_CALLS.with(std::cell::Cell::get);
        let second = catch_up_into_bounded(&repo, &repo, None);
        let recovers_after = codex::CODEX_RECOVER_CALLS.with(std::cell::Cell::get);
        pass::RESUME_BUDGET.with(|b| b.set(prev_budget));

        assert_eq!(
            recovers_after - recovers_before,
            0,
            "incremental Codex resume must restore parser_state from host index without calling CodexParser::recover"
        );
        assert!(!second.truncated, "{second:?}");
        assert_eq!(second.recorded, 1, "{second:?}");
    });

    let events: Vec<_> = ledger::tail(&repo, 0, 5000)
        .unwrap()
        .into_iter()
        .filter(|e| e.actor_id.as_deref() == Some("codex"))
        .collect();
    assert_eq!(events.len(), 2, "{events:?}");
    assert!(events
        .iter()
        .all(|e| e.session_id.as_deref() == Some("T-const")));
}

#[test]
fn onboarding_new_repo_replays_only_indexed_matching_files() {
    let (_d1, repo_a) = make_git_repo("onboard_a");
    let (_d2, repo_b) = make_git_repo("onboard_b");
    let claude = tempfile::tempdir().unwrap();
    let idx_dir = tempfile::tempdir().unwrap();
    let idx_path = idx_dir.path().join("transcript_index.sqlite");

    let file_a = claude.path().join("slug/a.jsonl");
    let file_b = claude.path().join("slug/b.jsonl");
    write_lines(
        &file_a,
        &[claude_edit(&repo_a, "S-a", 1, &format!("{repo_a}/a.rs"))],
    );
    write_lines(
        &file_b,
        &[claude_edit(&repo_b, "S-b", 2, &format!("{repo_b}/b.rs"))],
    );
    let len_b = std::fs::metadata(&file_b).unwrap().len();

    with_isolated_host(claude.path(), None, &idx_path, || {
        // First catch-up only monitors repo A; host index records both files.
        let out_a = catch_up_into_bounded(&repo_a, &repo_a, None);
        assert!(out_a.error.is_empty(), "{out_a:?}");
        assert_eq!(transcript_event_count(&repo_a), 1);

        // Later, repo B is onboarded. Only file_b should be replayed, never file_a.
        let bytes_before = pass::BYTES_READ.with(std::cell::Cell::get);
        let out_b = catch_up_into_bounded(&repo_b, &repo_b, None);
        let bytes_read = pass::BYTES_READ.with(std::cell::Cell::get) - bytes_before;

        assert!(out_b.error.is_empty(), "{out_b:?}");
        assert_eq!(transcript_event_count(&repo_b), 1);
        assert_eq!(
            bytes_read, len_b,
            "onboarding repo B must replay only file_b ({len_b} bytes), not unrelated file_a"
        );
    });
}

#[test]
fn deleting_host_index_rebuilds_cleanly_without_duplicate_ledger_rows() {
    let (_d, repo) = make_git_repo("rebuild_repo");
    let claude = tempfile::tempdir().unwrap();
    let idx_dir = tempfile::tempdir().unwrap();
    let idx_path = idx_dir.path().join("transcript_index.sqlite");

    write_lines(
        &claude.path().join("slug/r.jsonl"),
        &[
            claude_edit(&repo, "S-r", 1, &format!("{repo}/one.rs")),
            claude_edit(&repo, "S-r", 2, &format!("{repo}/two.rs")),
        ],
    );

    with_isolated_host(claude.path(), None, &idx_path, || {
        let first = catch_up_into_bounded(&repo, &repo, None);
        assert!(first.error.is_empty(), "{first:?}");
        assert_eq!(transcript_event_count(&repo), 2);

        // Delete the host index database and WAL/SHM sidecars.
        let _ = std::fs::remove_file(&idx_path);
        let _ = std::fs::remove_file(idx_path.with_extension("sqlite-wal"));
        let _ = std::fs::remove_file(idx_path.with_extension("sqlite-shm"));
        assert!(!idx_path.exists());

        // Also drop per-repo cursors to prove row identity checks refuse duplicates.
        let keys = vec![ledger::transcript_key(&claude.path().join("slug/r.jsonl"))];
        ledger::forget_transcripts(&repo, &repo, &keys).unwrap();

        let rebuilt = catch_up_into_bounded(&repo, &repo, None);
        assert!(idx_path.exists(), "host index must be recreated cleanly");
        assert_eq!(rebuilt.recorded, 0, "no duplicate rows may be recorded");
        assert_eq!(
            rebuilt.duplicates_refused, 2,
            "existing ledger row identity checks must refuse both duplicates"
        );
    });

    assert_eq!(transcript_event_count(&repo), 2);
}

#[test]
fn concurrent_runs_against_shared_host_index_avoid_duplicates_and_lock_errors() {
    let (_d1, repo1) = make_git_repo("conc1");
    let (_d2, repo2) = make_git_repo("conc2");
    let claude = tempfile::tempdir().unwrap();
    let idx_dir = tempfile::tempdir().unwrap();
    let idx_path = idx_dir.path().join("transcript_index.sqlite");

    write_lines(
        &claude.path().join("slug/c1.jsonl"),
        &[claude_edit(&repo1, "S-c1", 1, &format!("{repo1}/a.rs"))],
    );
    write_lines(
        &claude.path().join("slug/c2.jsonl"),
        &[claude_edit(&repo2, "S-c2", 2, &format!("{repo2}/b.rs"))],
    );

    with_isolated_host(claude.path(), None, &idx_path, || {
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for i in 0..6 {
                let target = if i % 2 == 0 {
                    repo1.clone()
                } else {
                    repo2.clone()
                };
                let idx = idx_path.clone();
                handles.push(scope.spawn(move || {
                    let _guard = host_index::test_index_path::set(idx);
                    catch_up_into_bounded(&target, &target, None)
                }));
            }
            for h in handles {
                let res = h.join().expect("worker did not panic");
                assert!(res.error.is_empty(), "no SQLite lock failures: {res:?}");
            }
        });
    });

    assert_eq!(transcript_event_count(&repo1), 1);
    assert_eq!(transcript_event_count(&repo2), 1);
}

#[test]
fn stale_host_index_entries_are_pruned_and_host_index_stores_no_commands() {
    let (_d, repo) = make_git_repo("prune_and_privacy");
    let claude = tempfile::tempdir().unwrap();
    let idx_dir = tempfile::tempdir().unwrap();
    let idx_path = idx_dir.path().join("transcript_index.sqlite");

    let secret_cmd = "echo SUPER_SECRET_TOKEN_XYZ_98765";
    let gone = claude.path().join("slug/gone.jsonl");
    let kept = claude.path().join("slug/kept.jsonl");
    write_lines(&gone, &[claude_bash(&repo, "S-p1", 1, secret_cmd)]);
    write_lines(
        &kept,
        &[claude_edit(&repo, "S-p2", 2, &format!("{repo}/k.rs"))],
    );

    with_isolated_host(claude.path(), None, &idx_path, || {
        let first = catch_up_into_bounded(&repo, &repo, None);
        assert!(first.error.is_empty(), "{first:?}");
        assert_eq!(transcript_event_count(&repo), 2);
        let idx = host_index::HostIndex::open_at(idx_path.clone()).unwrap();
        assert_eq!(idx.file_count().unwrap(), 2);

        // Privacy guardrail: raw command/prompt text must never appear in host index DB.
        let raw_db = std::fs::read(&idx_path).unwrap();
        assert!(
            !raw_db
                .windows(secret_cmd.len())
                .any(|w| w == secret_cmd.as_bytes()),
            "host index must never store raw commands or prompts"
        );

        // Delete one transcript and run a complete walk.
        std::fs::remove_file(&gone).unwrap();
        let second = catch_up_into_bounded(&repo, &repo, None);
        assert_eq!(second.walk_complete, Some(true), "{second:?}");
        assert!(!second.truncated, "{second:?}");
        assert_eq!(
            idx.file_count().unwrap(),
            1,
            "stale host index entry must be pruned on a complete walk"
        );
    });
}

#[test]
fn moving_repo_reanchors_ledger_identity_and_host_delivery_watermarks() {
    let parent = tempfile::tempdir().unwrap();
    let old_dir = parent.path().join("repo_old");
    std::fs::create_dir_all(&old_dir).unwrap();
    let old_canon = old_dir.canonicalize().unwrap();
    git_in(&old_canon, &["init", "-b", "main"]);
    std::fs::write(old_canon.join("README.md"), "seed\n").unwrap();
    git_in(&old_canon, &["add", "README.md"]);
    git_in(&old_canon, &["commit", "-m", "seed"]);
    let old_path = crate::test_support::canonical_slash_path(&old_canon)
        .unwrap()
        .to_string_lossy()
        .into_owned();

    let claude = tempfile::tempdir().unwrap();
    let idx_dir = tempfile::tempdir().unwrap();
    let idx_path = idx_dir.path().join("transcript_index.sqlite");

    write_lines(
        &claude.path().join("slug/moved.jsonl"),
        &[claude_edit(
            &old_path,
            "S-move",
            1,
            &format!("{old_path}/a.rs"),
        )],
    );

    with_isolated_host(claude.path(), None, &idx_path, || {
        let first = catch_up_into_bounded(&old_path, &old_path, None);
        assert!(first.error.is_empty(), "{first:?}");
        assert_eq!(transcript_event_count(&old_path), 1);
        let idx = host_index::HostIndex::open_at(idx_path.clone()).unwrap();
        assert_eq!(
            idx.delivery_watermarks(&old_path, &[old_path.as_str()])
                .unwrap()
                .len(),
            1
        );

        // Rename the repository directory on disk and mark the new path trusted.
        ledger::tests_support::reset_registry_for(&old_path);
        let new_dir = parent.path().join("repo_new");
        std::fs::rename(&old_canon, &new_dir).unwrap();
        let new_canon = new_dir.canonicalize().unwrap();
        crate::test_support::trust_repo(&new_canon);
        let new_path = crate::test_support::canonical_slash_path(&new_canon)
            .unwrap()
            .to_string_lossy()
            .into_owned();

        let after_move = catch_up_into_bounded(&new_path, &new_path, None);
        assert!(
            !after_move.reanchored_from.is_empty(),
            "settle_identity must report reanchored_from after repo rename: {after_move:?}"
        );
        assert!(
            idx.delivery_watermarks(&old_path, &[old_path.as_str()])
                .unwrap()
                .is_empty(),
            "old repo delivery watermarks must be migrated"
        );
        assert_eq!(
            idx.delivery_watermarks(&new_path, &[new_path.as_str()])
                .unwrap()
                .len(),
            1,
            "new repo delivery watermarks must be re-anchored"
        );
    });
}

#[test]
fn idle_repo_still_runs_ledger_prune_expired_normally() {
    let (_d1, repo_active) = make_git_repo("prune_active");
    let (_d2, repo_idle) = make_git_repo("prune_idle");
    let claude = tempfile::tempdir().unwrap();
    let idx_dir = tempfile::tempdir().unwrap();
    let idx_path = idx_dir.path().join("transcript_index.sqlite");

    write_lines(
        &claude.path().join("slug/only_active.jsonl"),
        &[claude_edit(
            &repo_active,
            "S-act",
            1,
            &format!("{repo_active}/a.rs"),
        )],
    );

    with_isolated_host(claude.path(), None, &idx_path, || {
        // Initialize the idle repo ledger via a normal ledger::tail call (no prune yet),
        // then insert 1 expired row + RETAIN_NEWEST_EVENTS recent rows in one transaction
        // so ledger::prune_expired has a prunable candidate beyond the newest-events floor.
        let _ = ledger::tail(&repo_idle, 0, 1).unwrap();
        {
            let mut conn = rusqlite::Connection::open(ledger::ledger_path(&repo_idle)).unwrap();
            let tx = conn.transaction().unwrap();
            let mut stmt = tx
                .prepare(
                    "INSERT INTO events (
                        ulid, ts_utc, repo_path, worktree_path, action,
                        actor_kind, actor_id, outcome
                     ) VALUES (?1, ?2, ?3, ?4, 'test.seed', 'human', 'tester', 'ok')",
                )
                .unwrap();
            stmt.execute(rusqlite::params![
                "00000000000000000000000000",
                "2020-01-01T00:00:00.000Z",
                &repo_idle,
                &repo_idle,
            ])
            .unwrap();
            let now_ts = "2099-01-01T00:00:00.000Z";
            for i in 0..ledger::RETAIN_NEWEST_EVENTS {
                let ulid = format!("01ZZZZZZZZZZZZZZ{:010}", i);
                stmt.execute(rusqlite::params![&ulid, &now_ts, &repo_idle, &repo_idle])
                    .unwrap();
            }
            drop(stmt);
            tx.commit().unwrap();
        }

        // Run a host-dispatched cycle on the idle repo: prune_expired must delete
        // the expired row while still performing zero transcript_cursors writes.
        let cycle = scan_host_transcripts().expect("host cycle");
        let r_idle = catch_up_into_with_host(&repo_idle, &repo_idle, Some(&cycle));
        assert!(r_idle.error.is_empty(), "{r_idle:?}");
        assert!(
            r_idle.pruned >= 1,
            "ledger::prune_expired must still prune expired rows on idle repos: {r_idle:?}"
        );
        assert_eq!(
            cursor_count(&repo_idle),
            0,
            "idle repo must still receive zero transcript_cursors writes"
        );
    });
}
