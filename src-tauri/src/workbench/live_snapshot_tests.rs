use super::*;
use dc_store::Store;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

fn call(host: &WorkbenchState, method: &str, body: Value) -> Result<Value, WorkbenchError> {
    host.with_store(|store| query(store, method, &body.to_string()))
}

/// A provider thread id in the canonical UUID shape: the peer roster keeps a
/// `provider_session_id` only in that shape and drops any other value.
const THREAD_SYNC_ID: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";

fn setup_checkout(root: &Path, name: &str) -> (String, String) {
    let dir = root.join(name);
    std::fs::create_dir_all(dir.join(".git")).unwrap();
    let dir = std::fs::canonicalize(&dir).unwrap();
    let git = dir.join(".git");
    (
        dir.to_str().unwrap().to_owned(),
        git.to_str().unwrap().to_owned(),
    )
}

fn seed_repo_and_task(host: &WorkbenchState, repo_id: &str, task_id: &str, git_dir: &str) {
    call(
        host,
        "repositories.put",
        json!({
            "id": repo_id,
            "request_id": format!("req-{repo_id}"),
            "expected_revision": 0,
            "name": repo_id,
            "identity_key": format!("local:{git_dir}"),
        }),
    )
    .unwrap();
    call(
        host,
        "items.put",
        json!({
            "id": task_id,
            "request_id": format!("req-{task_id}"),
            "expected_revision": 0,
            "title": format!("Task {task_id}"),
            "repository_ids": [repo_id],
            "primary_repository_id": repo_id,
        }),
    )
    .unwrap();
}

#[test]
fn missing_profile_returns_empty_snapshot_without_creating_db() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("missing-profile.db");
    let host = WorkbenchState::for_profile(&path);

    let out = host.request("runs.live_snapshot", "{}").unwrap();
    assert_eq!(out["ok"], true);
    assert_eq!(out["runs"], json!([]));
    assert_eq!(out["complete"], true);
    assert_eq!(out["working_complete"], true);
    assert_eq!(out["pending"], json!({}));
    assert!(!path.exists(), "snapshot read must not create profile file");
}

#[test]
fn rejects_non_object_or_malformed_input() {
    let dir = tempfile::tempdir().unwrap();
    let host = WorkbenchState::for_profile(&dir.path().join("profile.db"));
    for bad in ["[]", "123", "\"hello\"", "not json"] {
        assert_eq!(
            host.request("runs.live_snapshot", bad).unwrap_err().code,
            "invalid_input",
            "expected invalid_input for {bad}"
        );
    }
}

#[test]
fn returns_exact_holding_runs_filters_host_review_decisions_and_syncs_peers() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profile.db");
    let host = WorkbenchState::for_profile(&path);

    let (cwd1, git1) = setup_checkout(dir.path(), "repo1");
    let (cwd2, git2) = setup_checkout(dir.path(), "repo2");
    let (cwd3, git3) = setup_checkout(dir.path(), "repo3");
    let (cwd4, git4) = setup_checkout(dir.path(), "repo4");
    let (cwd5, git5) = setup_checkout(dir.path(), "repo5");

    // The peer sync writes under the repository's Git common directory and
    // refuses a path that is not an admitted repository, so the checkout
    // whose roster this test reads is a real, approved one.
    {
        use crate::procguard::LockedSpawn;
        let out = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main", &cwd1])
            .output_locked()
            .expect("git init");
        assert!(
            out.status.success(),
            "git init failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        crate::test_support::trust_repo(Path::new(&cwd1));
    }

    seed_repo_and_task(&host, "r1", "t1", &git1);
    seed_repo_and_task(&host, "r2", "t2", &git2);
    seed_repo_and_task(&host, "r3", "t3", &git3);
    seed_repo_and_task(&host, "r4", "t4", &git4);
    seed_repo_and_task(&host, "r5", "t5", &git5);

    let oid = "0123456789abcdef0123456789abcdef01234567";
    let pid = std::process::id();
    let birth = super::super::process_birth::read(pid).unwrap();

    // 1. Managed running run with provider_thread_id and decisions
    call(
        &host,
        "runs.prepare",
        json!({
            "id": "run-running",
            "request_id": "prep-running",
            "expected_revision": 0,
            "kind": "managed",
            "task_id": "t1",
            "source_revision": 1,
            "repository_id": "r1",
            "repository_revision": 1,
            "provider": "codex",
            "permission_mode": "ask",
            "cwd": cwd1,
            "git_dir": git1,
            "git_common_dir": git1,
            "head_oid": oid,
            "head_ref": "refs/heads/main",
            "max_active_runs": 8,
        }),
    )
    .unwrap();
    call(
        &host,
        "runs.claim",
        json!({
            "id": "run-running",
            "request_id": "claim-running",
            "expected_revision": 1,
            "owner_id": "owner-1",
            "session_id": "sess-1",
            "kind": "managed",
        }),
    )
    .unwrap();
    call(
        &host,
        "runs.started",
        json!({
            "id": "run-running",
            "request_id": "start-running",
            "expected_revision": 2,
            "owner_id": "owner-1",
            "session_id": "sess-1",
            "process_id": pid,
            "process_start": birth,
        }),
    )
    .unwrap();
    // Attach provider_thread_id so sync_peer_from_run_item is triggered. A
    // managed attempt reports its thread through `runs.protocol`;
    // `runs.bind_thread` is for external terminal and Mavi attempts.
    call(
        &host,
        "runs.protocol",
        json!({
            "id": "run-running",
            "request_id": "bind-running",
            "expected_revision": 3,
            "owner_id": "owner-1",
            "session_id": "sess-1",
            "provider_state": "ready",
            "provider_thread_id": THREAD_SYNC_ID,
            "effective_configuration": json!({"cwd": cwd1, "sandbox": {"type": "none"}}).to_string(),
            "output": "",
            "output_truncated": false,
        }),
    )
    .unwrap();

    // Two actionable provider decisions on run-running, and two host review
    // decisions asked for on it. A review is raised only for a run that has
    // ended, so the store refuses those on a live run: that refusal is why a
    // holding run never shows one as pending.
    let deadline = unix_now() + 300;
    for (idx, kind) in [
        (1, "permission"),
        (2, "question"),
        (3, "change_review"),
        (4, "merge_unreviewed"),
    ] {
        let created = call(
            &host,
            "decisions.create",
            json!({
                "id": format!("dec-{idx}"),
                "request_id": format!("dec-{idx}"),
                "expected_revision": 0,
                "run_id": "run-running",
                "owner_id": "owner-1",
                "session_id": "sess-1",
                "provider_thread_id": THREAD_SYNC_ID,
                "provider_turn_id": "turn-1",
                "protocol_request_id": format!("proto-{idx}"),
                "kind": kind,
                "payload": "{}",
                "payload_digest": "a".repeat(64),
                "deadline": deadline,
            }),
        );
        if idx <= 2 {
            created.unwrap();
        } else {
            assert_eq!(created.unwrap_err().code, "invalid_state", "{kind}");
        }
    }

    // 2. Starting external_terminal run
    call(
        &host,
        "runs.prepare",
        json!({
            "id": "run-starting",
            "request_id": "prep-starting",
            "expected_revision": 0,
            "kind": "external_terminal",
            "task_id": "t2",
            "source_revision": 1,
            "repository_id": "r2",
            "repository_revision": 1,
            "provider": "claude",
            "permission_mode": "ask",
            "cwd": cwd2,
            "git_dir": git2,
            "git_common_dir": git2,
            "head_oid": oid,
            "head_ref": "refs/heads/main",
            "max_active_runs": 8,
        }),
    )
    .unwrap();
    call(
        &host,
        "runs.claim",
        json!({
            "id": "run-starting",
            "request_id": "claim-starting",
            "expected_revision": 1,
            "owner_id": "owner-2",
            "session_id": "sess-2",
            "kind": "external_terminal",
        }),
    )
    .unwrap();

    // 3. Prepared run
    call(
        &host,
        "runs.prepare",
        json!({
            "id": "run-prepared",
            "request_id": "prep-prepared",
            "expected_revision": 0,
            "kind": "managed",
            "task_id": "t3",
            "source_revision": 1,
            "repository_id": "r3",
            "repository_revision": 1,
            "provider": "claude",
            "permission_mode": "ask",
            "cwd": cwd3,
            "git_dir": git3,
            "git_common_dir": git3,
            "head_oid": oid,
            "head_ref": "refs/heads/main",
            "max_active_runs": 8,
        }),
    )
    .unwrap();

    // 4. Unresolved run
    call(
        &host,
        "runs.prepare",
        json!({
            "id": "run-unresolved",
            "request_id": "prep-unresolved",
            "expected_revision": 0,
            "kind": "external_terminal",
            "task_id": "t4",
            "source_revision": 1,
            "repository_id": "r4",
            "repository_revision": 1,
            "provider": "claude",
            "permission_mode": "ask",
            "cwd": cwd4,
            "git_dir": git4,
            "git_common_dir": git4,
            "head_oid": oid,
            "head_ref": "refs/heads/main",
            "max_active_runs": 8,
        }),
    )
    .unwrap();
    call(
        &host,
        "runs.claim",
        json!({
            "id": "run-unresolved",
            "request_id": "claim-unresolved",
            "expected_revision": 1,
            "owner_id": "owner-4",
            "session_id": "sess-4",
            "kind": "external_terminal",
        }),
    )
    .unwrap();
    // Move to unresolved directly via SQLite (reconciler path).
    host.with_store(|store| {
        store
            .connection()
            .execute(
                // `state` is generated from the body.
                "UPDATE work_runs SET body=json_set(body,'$.state','unresolved') WHERE id='run-unresolved'",
                [],
            )
            .unwrap();
        Ok(())
    })
    .unwrap();

    // 5. Exited run (must be excluded from holding snapshot)
    call(
        &host,
        "runs.prepare",
        json!({
            "id": "run-exited",
            "request_id": "prep-exited",
            "expected_revision": 0,
            "kind": "external_terminal",
            "task_id": "t5",
            "source_revision": 1,
            "repository_id": "r5",
            "repository_revision": 1,
            "provider": "claude",
            "permission_mode": "ask",
            "cwd": cwd5,
            "git_dir": git5,
            "git_common_dir": git5,
            "head_oid": oid,
            "head_ref": "refs/heads/main",
            "max_active_runs": 8,
        }),
    )
    .unwrap();
    call(
        &host,
        "runs.cancel",
        json!({
            "id": "run-exited",
            "request_id": "cancel-exited",
            "expected_revision": 1,
        }),
    )
    .unwrap();

    // Measure PRAGMA data_version to verify strictly read-only behavior.
    let observer = rusqlite::Connection::open(&path).unwrap();
    let data_version = || -> i64 {
        observer
            .query_row("PRAGMA data_version", [], |row| row.get(0))
            .unwrap()
    };
    host.ensure_existing_profile_upgraded().unwrap();
    let version_before = data_version();

    let out = host.request("runs.live_snapshot", "{}").unwrap();
    assert_eq!(out["ok"], true);
    assert_eq!(out["complete"], true);
    assert_eq!(out["working_complete"], true);

    let mut run_ids: Vec<String> = out["runs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["id"].as_str().unwrap().to_owned())
        .collect();
    run_ids.sort();
    assert_eq!(
        run_ids,
        vec![
            "run-prepared",
            "run-running",
            "run-starting",
            "run-unresolved"
        ],
        "must return exact 4 holding runs and exclude cancelled/exited: {out}"
    );

    // Pending counts: only run-running is managed with a session_id; host review kinds excluded.
    assert_eq!(
        out["pending"],
        json!({
            "run-running": { "count": 2, "more": false }
        }),
        "pending must exclude change_review and merge_unreviewed: {out}"
    );

    // Verify read-only SQLite guarantee (no WAL commit).
    assert_eq!(
        data_version(),
        version_before,
        "runs.live_snapshot must not commit to SQLite"
    );

    // Verify sync_peer_from_run_item wrote peers.json with provider_session_id.
    let peers_path = Path::new(&git1).join("gitpulse/lanes/peers.json");
    assert!(
        peers_path.exists(),
        "sync_peer_from_run_item should have created {}",
        peers_path.display()
    );
    let peers_text = std::fs::read_to_string(&peers_path).unwrap();
    assert!(
        peers_text.contains(THREAD_SYNC_ID),
        "peers.json should contain provider_thread_id: {peers_text}"
    );
}

#[test]
fn reports_complete_and_working_complete_accurately_on_page_overflow() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("profile.db");
    let host = WorkbenchState::for_profile(&path);

    let (cwd, git) = setup_checkout(dir.path(), "repo");
    seed_repo_and_task(&host, "r1", "t1", &git);
    let now = unix_now();

    // Insert 101 prepared runs directly to overflow HOLDING_PAGE (100) for `prepared` only.
    let store = Store::open(&path).unwrap();
    let conn = store.connection();
    for i in 0..101 {
        let id = format!("prep-{i:03}");
        let body = json!({
            "id": id,
            "revision": 1,
            "updated_at": now,
            "kind": "external_terminal",
            "task_id": "t1",
            "source_revision": 1,
            "task_title": "Task t1",
            "repository_id": "r1",
            "provider": "claude",
            "permission_mode": "ask",
            "state": "prepared",
            "cwd": cwd,
            "git_dir": git,
            "git_common_dir": git,
            "created_at": now,
            "expires_at": now + 600,
            "session_id": null,
            "exit_code": null,
            "reason": "",
            "outcome_uncertain": false,
        })
        .to_string();
        conn.execute(
            // Every other column is generated from the body.
            "INSERT INTO work_runs (id, revision, body) VALUES (?1, 1, ?2)",
            rusqlite::params![id, body],
        )
        .unwrap();
    }
    drop(store);

    let out = host.request("runs.live_snapshot", "{}").unwrap();
    assert_eq!(
        out["complete"], false,
        "prepared overflow flips complete=false"
    );
    assert_eq!(
        out["working_complete"], true,
        "prepared overflow keeps working_complete=true"
    );
    assert_eq!(out["runs"].as_array().unwrap().len(), 100);

    // Now also insert 101 running runs to overflow `running`.
    let store = Store::open(&path).unwrap();
    let conn = store.connection();
    for i in 0..101 {
        let id = format!("run-{i:03}");
        let body = json!({
            "id": id,
            "revision": 1,
            "updated_at": now,
            "kind": "external_terminal",
            "task_id": "t1",
            "source_revision": 1,
            "task_title": "Task t1",
            "repository_id": "r1",
            "provider": "claude",
            "permission_mode": "ask",
            "state": "running",
            "cwd": cwd,
            "git_dir": git,
            "git_common_dir": git,
            "created_at": now,
            "expires_at": now + 600,
            "session_id": format!("sess-{i:03}"),
            "exit_code": null,
            "reason": "",
            "outcome_uncertain": false,
        })
        .to_string();
        conn.execute(
            // Every other column is generated from the body.
            "INSERT INTO work_runs (id, revision, body) VALUES (?1, 1, ?2)",
            rusqlite::params![id, body],
        )
        .unwrap();
    }
    drop(store);

    let out = host.request("runs.live_snapshot", "{}").unwrap();
    assert_eq!(out["complete"], false);
    assert_eq!(
        out["working_complete"], false,
        "running overflow flips working_complete=false"
    );
    assert_eq!(out["runs"].as_array().unwrap().len(), 200);
}
