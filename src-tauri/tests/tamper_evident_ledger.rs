//! End-to-end integration tests for the externalized tamper-evident ledger,
//! automatic legacy migration, PreToolUse hook guards, MCP tool-call capture,
//! PTY command capture (including non-echo password suppression), and
//! export-cursor-coordinated retention pruning.

use rusqlite::Connection;
use serde_json::json;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use waylode_lib::hooks::{
    run_collision_guard, run_command_gate, HookInput, PermissionDecision, BYPASS_PERMISSIONS,
};
use waylode_lib::ledger::seal::{AUDIT_CURSOR_PATH_ENV, LEDGER_DIR_ENV, STORAGE_CAP_BYTES_ENV};
use waylode_lib::ledger::{self, ActorKind, Draft, Outcome};
use waylode_lib::mcp::{self, Era, JsonRpcRequest};
use waylode_lib::terminal::command_audit::{
    record_terminal_command_sync, CommandLineAccumulator, MAX_COMMAND_CAPTURE_BYTES,
};
use waylode_lib::terminal::InputOrigin;

fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct EnvRestore {
    vars: Vec<(&'static str, Option<std::ffi::OsString>)>,
}

impl EnvRestore {
    fn set(pairs: &[(&'static str, Option<&Path>)]) -> Self {
        let mut vars = Vec::with_capacity(pairs.len());
        for &(k, v) in pairs {
            vars.push((k, std::env::var_os(k)));
            match v {
                Some(p) => std::env::set_var(k, p),
                None => std::env::remove_var(k),
            }
        }
        Self { vars }
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        for (k, prev) in self.vars.drain(..) {
            match prev {
                Some(v) => std::env::set_var(k, v),
                None => std::env::remove_var(k),
            }
        }
    }
}

fn init_temp_git_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("temp repo dir");
    let status = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(dir.path())
        .status()
        .expect("git init");
    assert!(status.success(), "git init failed");
    dir
}

#[test]
fn externalized_ledger_permissions_and_genesis_seal() {
    let _guard = env_lock();
    let ledger_root = tempfile::tempdir().expect("ledger root");
    let _env = EnvRestore::set(&[
        (LEDGER_DIR_ENV, Some(ledger_root.path())),
        (AUDIT_CURSOR_PATH_ENV, None),
        (STORAGE_CAP_BYTES_ENV, None),
    ]);

    let repo = init_temp_git_repo();
    let repo_str = repo.path().to_string_lossy().into_owned();

    let status = ledger::status(&repo_str);
    assert!(status.recording, "status error: {}", status.error);

    let db_path = ledger::ledger_path(&repo_str);
    assert!(
        db_path.starts_with(ledger_root.path()),
        "ledger path {} must live under external root {}",
        db_path.display(),
        ledger_root.path().display()
    );
    assert!(
        !ledger::legacy_ledger_path(&repo_str).exists(),
        "new repo must not create in-repo .devcouncil/ledger.sqlite"
    );

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = std::fs::metadata(db_path.parent().unwrap())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let file_mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "ledger dir must be 0o700");
        assert_eq!(file_mode, 0o600, "ledger db must be 0o600");
    }

    let integrity = status.integrity.expect("integrity populated");
    assert!(integrity.ok, "genesis verification failed: {integrity:?}");
    assert!(integrity.seal_valid, "genesis seal must be valid");
    assert_eq!(integrity.first_broken_seq, None);
}

#[test]
fn migrates_legacy_ledger_preserving_ids_ulids_and_timestamps() {
    let _guard = env_lock();
    let ledger_root = tempfile::tempdir().expect("ledger root");
    let _env = EnvRestore::set(&[
        (LEDGER_DIR_ENV, Some(ledger_root.path())),
        (AUDIT_CURSOR_PATH_ENV, None),
    ]);

    let repo = init_temp_git_repo();
    let repo_str = repo.path().to_string_lossy().into_owned();
    let legacy = ledger::legacy_ledger_path(&repo_str);
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();

    // Seed a legacy v1/v2 database directly at `<repo>/.devcouncil/ledger.sqlite`.
    {
        let conn = Connection::open(&legacy).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE events (
              id             INTEGER PRIMARY KEY,
              ulid           TEXT NOT NULL UNIQUE,
              ts_utc         TEXT NOT NULL,
              schema_version INTEGER NOT NULL DEFAULT 1,
              repo_path      TEXT NOT NULL,
              worktree_path  TEXT,
              actor_kind     TEXT NOT NULL,
              actor_id       TEXT,
              session_id     TEXT,
              task_id        TEXT,
              action         TEXT NOT NULL,
              object         TEXT,
              argv_json      TEXT,
              outcome        TEXT NOT NULL,
              verdict_json   TEXT,
              before_ref     TEXT,
              after_ref      TEXT,
              duration_ms    INTEGER,
              detail_json    TEXT
            );
            PRAGMA user_version = 1;
            "#,
        )
        .unwrap();
        let canon = std::fs::canonicalize(repo.path())
            .unwrap()
            .to_string_lossy()
            .into_owned();
        conn.execute(
            "INSERT INTO events (id, ulid, ts_utc, schema_version, repo_path, actor_kind, action, outcome)
             VALUES (7, '01LEGACY000000000000000001', '2025-01-10T10:00:00.000Z', 1, ?1, 'human', 'git.commit', 'ok'),
                    (12, '01LEGACY000000000000000002', '2025-01-10T11:00:00.000Z', 1, ?1, 'agent', 'git.push', 'ok')",
            rusqlite::params![canon],
        )
        .unwrap();
    }

    // First open migrates automatically, backfills hash chain, and appends `ledger.migrated`.
    let verification = ledger::verify_ledger(&repo_str).expect("verify migrated ledger");
    assert!(
        verification.ok,
        "migrated ledger must verify: {verification:?}"
    );
    assert!(verification.seal_valid);

    let events = ledger::tail(&repo_str, 0, 50).expect("tail migrated");
    assert_eq!(events.len(), 3, "2 legacy rows + 1 ledger.migrated row");
    assert_eq!(events[0].id, 7);
    assert_eq!(events[0].ulid, "01LEGACY000000000000000001");
    assert_eq!(events[0].ts_utc, "2025-01-10T10:00:00.000Z");
    assert_eq!(events[1].id, 12);
    assert_eq!(events[1].ulid, "01LEGACY000000000000000002");
    assert_eq!(events[1].ts_utc, "2025-01-10T11:00:00.000Z");
    assert_eq!(events[2].action, "ledger.migrated");
}

#[test]
fn triggers_block_mutations_and_verification_detects_out_of_band_tampering() {
    let _guard = env_lock();
    let ledger_root = tempfile::tempdir().expect("ledger root");
    let _env = EnvRestore::set(&[
        (LEDGER_DIR_ENV, Some(ledger_root.path())),
        (AUDIT_CURSOR_PATH_ENV, None),
    ]);

    let repo = init_temp_git_repo();
    let repo_str = repo.path().to_string_lossy().into_owned();

    for i in 1..=5 {
        ledger::append(Draft {
            repo_path: repo_str.clone(),
            actor_kind: Some(ActorKind::Agent),
            action: "git.commit".to_string(),
            object: Some(format!("commit-{i}")),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .expect("append event");
    }

    let clean = ledger::verify_ledger(&repo_str).expect("clean verify");
    assert!(clean.ok);
    assert_eq!(clean.checked_events, 5);

    let db_path = ledger::ledger_path(&repo_str);
    let raw = Connection::open(&db_path).expect("raw sqlite open");

    // 1. Triggers must block UPDATE and ad-hoc DELETE.
    let update_err = raw.execute("UPDATE events SET object = 'forged' WHERE id = 3", []);
    assert!(
        update_err.is_err(),
        "BEFORE UPDATE trigger must reject UPDATE"
    );
    let delete_err = raw.execute("DELETE FROM events WHERE id = 3", []);
    assert!(
        delete_err.is_err(),
        "BEFORE DELETE trigger must reject ad-hoc DELETE"
    );

    // 2. Simulate an out-of-band attacker dropping the trigger and editing row 3.
    raw.execute_batch("DROP TRIGGER trg_events_no_update;")
        .unwrap();
    raw.execute("UPDATE events SET object = 'tampered' WHERE id = 3", [])
        .unwrap();
    drop(raw);

    let tampered = ledger::verify_ledger(&repo_str).expect("verify tampered");
    assert!(!tampered.ok, "tampered ledger must fail verification");
    assert_eq!(
        tampered.first_broken_seq,
        Some(3),
        "must report first broken sequence id"
    );

    let status = ledger::status(&repo_str);
    let st_integrity = status.integrity.expect("status integrity");
    assert!(!st_integrity.ok);
    assert_eq!(st_integrity.first_broken_seq, Some(3));
}

#[test]
fn pretooluse_hooks_deny_bash_and_edit_targeting_legacy_or_external_ledger() {
    let _guard = env_lock();
    let ledger_root = tempfile::tempdir().expect("ledger root");
    let _env = EnvRestore::set(&[
        (LEDGER_DIR_ENV, Some(ledger_root.path())),
        (AUDIT_CURSOR_PATH_ENV, None),
    ]);

    let repo = init_temp_git_repo();
    let repo_str = repo.path().to_string_lossy().into_owned();
    let external_db = ledger::ledger_path(&repo_str);

    // 1. Bash command targeting legacy `.devcouncil/ledger.sqlite` (even in bypassPermissions).
    let bash_legacy = HookInput {
        tool_name: "Bash".into(),
        cwd: repo_str.clone(),
        command: "rm -f .devcouncil/ledger.sqlite".into(),
        permission_mode: BYPASS_PERMISSIONS.into(),
        session_id: "sess-1".into(),
        ..Default::default()
    };
    let out = run_command_gate(&bash_legacy);
    assert_eq!(
        out.hook_specific_output
            .as_ref()
            .and_then(|s| s.permission_decision),
        Some(PermissionDecision::Deny),
        "Bash rm targeting legacy ledger must be denied"
    );

    // 2. Bash command targeting external ledger directory.
    let bash_external = HookInput {
        tool_name: "Bash".into(),
        cwd: repo_str.clone(),
        command: format!("sqlite3 {} 'DELETE FROM events'", external_db.display()),
        permission_mode: BYPASS_PERMISSIONS.into(),
        session_id: "sess-1".into(),
        ..Default::default()
    };
    let out = run_command_gate(&bash_external);
    assert_eq!(
        out.hook_specific_output
            .as_ref()
            .and_then(|s| s.permission_decision),
        Some(PermissionDecision::Deny),
        "Bash sqlite3 targeting external ledger must be denied"
    );

    // 3. Edit tool targeting legacy `.devcouncil/ledger.sqlite`.
    let edit_legacy = HookInput {
        tool_name: "Edit".into(),
        cwd: repo_str.clone(),
        file_path: ".devcouncil/ledger.sqlite".into(),
        permission_mode: BYPASS_PERMISSIONS.into(),
        session_id: "sess-1".into(),
        ..Default::default()
    };
    let out = run_collision_guard(&edit_legacy);
    assert_eq!(
        out.hook_specific_output
            .as_ref()
            .and_then(|s| s.permission_decision),
        Some(PermissionDecision::Deny),
        "Edit targeting legacy ledger must be denied"
    );

    // 4. Edit tool targeting external ledger directory.
    let edit_external = HookInput {
        tool_name: "Write".into(),
        cwd: repo_str.clone(),
        file_path: external_db.to_string_lossy().into_owned(),
        permission_mode: BYPASS_PERMISSIONS.into(),
        session_id: "sess-1".into(),
        ..Default::default()
    };
    let out = run_collision_guard(&edit_external);
    assert_eq!(
        out.hook_specific_output
            .as_ref()
            .and_then(|s| s.permission_decision),
        Some(PermissionDecision::Deny),
        "Write targeting external ledger must be denied"
    );

    // Blocked attempts must be recorded in the ledger.
    let events = ledger::tail(&repo_str, 0, 50).expect("tail blocked events");
    let blocked_count = events
        .iter()
        .filter(|e| e.action == "hook.ledger_guard" && e.outcome == "blocked")
        .count();
    assert!(
        blocked_count >= 4,
        "expected >= 4 blocked hook.ledger_guard events, got {blocked_count}"
    );
}

#[test]
fn mcp_handle_tool_call_records_redacted_audit_event() {
    let _guard = env_lock();
    let ledger_root = tempfile::tempdir().expect("ledger root");
    let _env = EnvRestore::set(&[
        (LEDGER_DIR_ENV, Some(ledger_root.path())),
        (AUDIT_CURSOR_PATH_ENV, None),
    ]);

    let repo = init_temp_git_repo();
    let repo_str = repo.path().to_string_lossy().into_owned();
    // Construct synthetic PAT dynamically to avoid tripping static secret scanners.
    let fake_pat = format!("ghp_{}", "a1b2c3d4e5f6g7h8i9j0k1l2m3n4o5p6q7r8");

    let req = JsonRpcRequest {
        jsonrpc: "2.0".into(),
        id: Some(json!(1)),
        method: "tools/call".into(),
        params: json!({
            "name": "waylode_status",
            "arguments": {
                "repo_path": repo_str,
                "secret_note": fake_pat,
            }
        }),
    };
    let mut era = Era::Legacy;
    let _resp = mcp::process_request(req, &mut era);

    let events = ledger::tail(&repo_str, 0, 50).expect("tail mcp events");
    let mcp_ev = events
        .iter()
        .find(|e| e.action == "mcp.tool_call")
        .expect("mcp.tool_call event must be recorded");
    assert_eq!(mcp_ev.object.as_deref(), Some("waylode_status"));
    assert!(mcp_ev.duration_ms.is_some());
    let detail = mcp_ev.detail_json.as_deref().unwrap_or("");
    assert!(
        !detail.contains(&fake_pat),
        "secret in MCP arguments must be redacted before SQLite insertion: {detail}"
    );
}

#[test]
fn terminal_command_capture_records_commands_skips_no_echo_and_truncates() {
    let _guard = env_lock();
    let ledger_root = tempfile::tempdir().expect("ledger root");
    let _env = EnvRestore::set(&[
        (LEDGER_DIR_ENV, Some(ledger_root.path())),
        (AUDIT_CURSOR_PATH_ENV, None),
    ]);

    let repo = init_temp_git_repo();
    let repo_str = repo.path().to_string_lossy().into_owned();
    let fake_pat = format!("ghp_{}", "z9y8x7w6v5u4t3s2r1q0p9o8n7m6l5k4j3i2");

    let mut acc = CommandLineAccumulator::new();

    // 1. Echo enabled: submits a command containing a secret (must be redacted by ledger::prepare).
    let emitted = acc.feed(
        format!("curl -H 'Authorization: Bearer {fake_pat}' https://example.com\r").as_bytes(),
        InputOrigin::Human,
        true,
    );
    assert_eq!(emitted.len(), 1);
    assert!(!emitted[0].truncated);
    record_terminal_command_sync(&repo_str, "/bin/zsh", "term-42", &emitted[0]);

    // 2. Echo disabled (password prompt): must emit zero commands and wipe buffer.
    let secret_emitted = acc.feed(b"super-secret-password\r", InputOrigin::Human, false);
    assert!(
        secret_emitted.is_empty(),
        "non-echoed password prompt must produce no command text"
    );

    // 3. Oversized command line: must be truncated at MAX_COMMAND_CAPTURE_BYTES.
    let huge = format!("echo {}\n", "x".repeat(MAX_COMMAND_CAPTURE_BYTES + 500));
    let huge_emitted = acc.feed(huge.as_bytes(), InputOrigin::Orchestrator, true);
    assert_eq!(huge_emitted.len(), 1);
    assert!(huge_emitted[0].truncated);
    assert!(huge_emitted[0].command.len() <= MAX_COMMAND_CAPTURE_BYTES);
    record_terminal_command_sync(&repo_str, "/bin/zsh", "term-42", &huge_emitted[0]);

    let events = ledger::tail(&repo_str, 0, 50).expect("tail terminal events");
    let cmds: Vec<_> = events
        .iter()
        .filter(|e| e.action == "terminal.command")
        .collect();
    assert_eq!(cmds.len(), 2);
    assert_eq!(cmds[0].session_id.as_deref(), Some("term-42"));
    assert_eq!(cmds[0].actor_kind, "human");
    assert!(
        !cmds[0]
            .argv_json
            .as_deref()
            .unwrap_or("")
            .contains(&fake_pat),
        "secret in terminal command must be redacted"
    );
    assert_eq!(cmds[1].actor_kind, "agent");
    assert!(cmds[1]
        .detail_json
        .as_deref()
        .unwrap_or("")
        .contains("\"truncated\":true"));
}

#[test]
fn prune_respects_audit_upload_cursor_and_surfaces_storage_cap_warning() {
    let _guard = env_lock();
    let ledger_root = tempfile::tempdir().expect("ledger root");
    let cursor_dir = tempfile::tempdir().expect("cursor dir");
    let cursor_path = cursor_dir.path().join("audit-upload-cursor.json");

    // Two spaces: space-a uploaded through 2020-01-05, space-b only through 2020-01-02.
    // Minimum watermark is 2020-01-02T00:00:00.000Z.
    std::fs::write(
        &cursor_path,
        serde_json::to_vec(&json!({
            "spaces": {
                "space-a": {
                    "last_ulid": "01TEST00000000000000000005",
                    "last_ts_utc": "2020-01-05T00:00:00.000Z",
                    "head_seq": 5,
                    "head_sha256": "abc"
                },
                "space-b": {
                    "last_ulid": "01TEST00000000000000000002",
                    "last_ts_utc": "2020-01-02T00:00:00.000Z",
                    "head_seq": 2,
                    "head_sha256": "def"
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let _env = EnvRestore::set(&[
        (LEDGER_DIR_ENV, Some(ledger_root.path())),
        (AUDIT_CURSOR_PATH_ENV, Some(&cursor_path)),
        (STORAGE_CAP_BYTES_ENV, None),
    ]);

    let repo = init_temp_git_repo();
    let repo_str = repo.path().to_string_lossy().into_owned();

    // Seed 4 historical events (2020-01-01..2020-01-04) in a legacy ledger so
    // first open migrates, hash-chains, and seals them cleanly.
    let legacy = ledger::legacy_ledger_path(&repo_str);
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    {
        let conn = Connection::open(&legacy).unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE events (
              id             INTEGER PRIMARY KEY,
              ulid           TEXT NOT NULL UNIQUE,
              ts_utc         TEXT NOT NULL,
              schema_version INTEGER NOT NULL DEFAULT 1,
              repo_path      TEXT NOT NULL,
              worktree_path  TEXT,
              actor_kind     TEXT NOT NULL,
              actor_id       TEXT,
              session_id     TEXT,
              task_id        TEXT,
              action         TEXT NOT NULL,
              object         TEXT,
              argv_json      TEXT,
              outcome        TEXT NOT NULL,
              verdict_json   TEXT,
              before_ref     TEXT,
              after_ref      TEXT,
              duration_ms    INTEGER,
              detail_json    TEXT
            );
            PRAGMA user_version = 1;
            "#,
        )
        .unwrap();
        let canon = std::fs::canonicalize(repo.path())
            .unwrap()
            .to_string_lossy()
            .into_owned();
        conn.execute(
            "INSERT INTO events (id, ulid, ts_utc, schema_version, repo_path, actor_kind, action, outcome)
             VALUES (1, '01OLD000000000000000000001', '2020-01-01T00:00:00.000Z', 1, ?1, 'system', 'git.commit', 'ok'),
                    (2, '01OLD000000000000000000002', '2020-01-02T00:00:00.000Z', 1, ?1, 'system', 'git.commit', 'ok'),
                    (3, '01OLD000000000000000000003', '2020-01-03T00:00:00.000Z', 1, ?1, 'system', 'git.commit', 'ok'),
                    (4, '01OLD000000000000000000004', '2020-01-04T00:00:00.000Z', 1, ?1, 'system', 'git.commit', 'ok')",
            rusqlite::params![canon],
        )
        .unwrap();
    }
    assert!(ledger::verify_ledger(&repo_str).unwrap().ok);

    // Prune with older_than_days = 1, keep_newest = 1:
    // Without cursor coordination, rows 1, 2, 3, 4 would all be eligible (row 5 is `ledger.migrated` today).
    // With cursor coordination (min watermark 2020-01-02), ONLY row 1 may be deleted!
    let deleted = ledger::prune_events(&repo_str, 1, 1).expect("prune_events");
    assert_eq!(
        deleted, 1,
        "must only delete rows strictly older than min Space cursor"
    );

    let remaining = ledger::tail(&repo_str, 0, 50).expect("tail after prune");
    assert_eq!(remaining.len(), 4, "rows 2, 3, 4 + ledger.migrated row 5");
    assert_eq!(remaining[0].id, 2);
    assert_eq!(remaining[1].id, 3);
    assert_eq!(remaining[2].id, 4);
    assert_eq!(remaining[3].action, "ledger.migrated");

    // Hash chain must still verify cleanly after controlled retention pruning!
    let after_prune = ledger::verify_ledger(&repo_str).expect("verify after prune");
    assert!(
        after_prune.ok,
        "controlled prune must keep hash chain valid: {after_prune:?}"
    );

    // Setting a tiny storage cap must surface a loud warning in LedgerStatus.
    std::env::set_var(STORAGE_CAP_BYTES_ENV, "1");
    let st = ledger::status(&repo_str);
    assert!(
        st.storage_cap_warning
            .as_deref()
            .is_some_and(|w| w.contains("exceeds safety cap")),
        "expected storage_cap_warning in LedgerStatus, got {:?}",
        st.storage_cap_warning
    );
    std::env::remove_var(STORAGE_CAP_BYTES_ENV);
}
