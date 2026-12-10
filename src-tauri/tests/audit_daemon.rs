//! End-to-end integration tests for the privilege-separated audit writer daemon
//! (`waylode-auditd`), Unix socket RPC with OS peer-credential validation,
//! export-cursor-gated retention pruning, degraded mode / fail-closed policy,
//! and legacy `.devcouncil/ledger.sqlite` import with SHA-256 hash chaining.

#![cfg(unix)]

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex, OnceLock};

use waylode_lib::ledger::audit_daemon::{
    check_fail_closed_gate, AuditClient, AuditServer, AuditStore, ExportCursor, Response,
    AUDIT_FAIL_CLOSED_ENV, AUDIT_SOCKET_ENV, GENESIS_HASH,
};
use waylode_lib::ledger::{
    self, ActorKind, Draft, EventQuery, Outcome, STATE_DEGRADED, STATE_RECORDING,
};

fn env_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

struct EnvRestore {
    prev_socket: Option<String>,
    prev_fail_closed: Option<String>,
}

impl EnvRestore {
    fn set(socket: Option<&std::path::Path>, fail_closed: Option<&str>) -> Self {
        let prev_socket = std::env::var(AUDIT_SOCKET_ENV).ok();
        let prev_fail_closed = std::env::var(AUDIT_FAIL_CLOSED_ENV).ok();
        match socket {
            Some(p) => std::env::set_var(AUDIT_SOCKET_ENV, p),
            None => std::env::remove_var(AUDIT_SOCKET_ENV),
        }
        match fail_closed {
            Some(v) => std::env::set_var(AUDIT_FAIL_CLOSED_ENV, v),
            None => std::env::remove_var(AUDIT_FAIL_CLOSED_ENV),
        }
        Self {
            prev_socket,
            prev_fail_closed,
        }
    }
}

impl Drop for EnvRestore {
    fn drop(&mut self) {
        match &self.prev_socket {
            Some(v) => std::env::set_var(AUDIT_SOCKET_ENV, v),
            None => std::env::remove_var(AUDIT_SOCKET_ENV),
        }
        match &self.prev_fail_closed {
            Some(v) => std::env::set_var(AUDIT_FAIL_CLOSED_ENV, v),
            None => std::env::remove_var(AUDIT_FAIL_CLOSED_ENV),
        }
    }
}

fn sample_draft(repo: &str, action: &str, object: &str) -> Draft {
    Draft {
        repo_path: repo.to_string(),
        actor_kind: Some(ActorKind::Agent),
        action: action.to_string(),
        object: Some(object.to_string()),
        outcome: Some(Outcome::Ok),
        ..Default::default()
    }
}

#[test]
fn unix_socket_append_query_permissions_and_redaction() {
    let _guard = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let storage = tmp.path().join("audit-storage");
    let sock = tmp.path().join("run").join("audit.sock");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let repo_str = repo.to_string_lossy().to_string();

    let store = Arc::new(AuditStore::open(storage.clone()).unwrap());
    let server =
        AuditServer::start(sock.clone(), Arc::clone(&store), HashSet::new(), 0o600).unwrap();

    // Protected storage directory is strictly 0o700.
    assert_eq!(
        std::fs::metadata(&storage).unwrap().permissions().mode() & 0o777,
        0o700
    );

    let _env = EnvRestore::set(Some(&sock), None);

    // Route writes and reads through ledger::* public APIs in daemon mode.
    let fake_token = format!("{}_{}", "ghp", "123456789012345678901234567890123456");
    let id1 = ledger::append(sample_draft(
        &repo_str,
        "mcp.tool_call",
        &format!("token={fake_token}"),
    ))
    .unwrap();
    assert_eq!(id1, 1);

    let id2 = ledger::record(sample_draft(&repo_str, "terminal.command", "git status")).unwrap();
    assert_eq!(id2, 2);

    // Ledger file inside daemon storage is 0o600, and legacy repo .devcouncil was NOT created.
    let db_path = store.db_path_for_repo(&repo_str);
    assert_eq!(
        std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        !ledger::ledger_path(&repo_str).exists(),
        "daemon mode must not create user-writable .devcouncil/ledger.sqlite"
    );

    let tailed = ledger::tail(&repo_str, 0, 10).unwrap();
    assert_eq!(tailed.len(), 2);
    assert_eq!(tailed[0].action, "mcp.tool_call");
    assert!(
        !tailed[0]
            .object
            .as_deref()
            .unwrap_or("")
            .contains(&fake_token[..14]),
        "secret must be redacted"
    );
    assert_eq!(tailed[1].action, "terminal.command");
    assert_eq!(tailed[1].object.as_deref(), Some("git status"));

    let queried = ledger::query_readonly_page(&repo_str, &EventQuery::default(), 1024 * 1024)
        .unwrap()
        .unwrap();
    assert_eq!(queried.events.len(), 2);
    assert_eq!(ledger::latest_cursor(&repo_str).unwrap(), 2);

    let status = ledger::status(&repo_str);
    assert!(status.recording);
    assert!(!status.degraded);
    assert_eq!(status.recording_state, STATE_RECORDING);

    let chain = AuditClient::new(sock.clone())
        .verify_chain(&repo_str)
        .unwrap();
    assert!(chain.verified);
    assert_eq!(chain.checked_rows, 2);

    server.shutdown();
}

#[test]
fn strict_append_only_socket_rejects_sql_and_delete_requests() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(AuditStore::open(tmp.path().join("storage")).unwrap());
    let sock = tmp.path().join("audit.sock");
    let server =
        AuditServer::start(sock.clone(), Arc::clone(&store), HashSet::new(), 0o600).unwrap();

    for payload in [
        r#"{"op":"sql","query":"DELETE FROM events;"}"#,
        r#"{"op":"delete_events","ids":[1,2]}"#,
        r#"{"op":"ping","sql":"DROP TABLE events;"}"#,
    ] {
        let mut stream = UnixStream::connect(&sock).unwrap();
        stream.write_all(format!("{payload}\n").as_bytes()).unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        let resp: Response = serde_json::from_str(line.trim_end()).unwrap();
        match resp {
            Response::Error { code, .. } => assert_eq!(code, "invalid_request"),
            other => panic!("expected invalid_request, got {other:?}"),
        }
    }

    server.shutdown();
}

#[test]
fn stopping_daemon_marks_status_degraded_and_enforces_fail_open_vs_fail_closed() {
    let _guard = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(AuditStore::open(tmp.path().join("storage")).unwrap());
    let sock = tmp.path().join("audit.sock");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let repo_str = repo.to_string_lossy().to_string();

    let server =
        AuditServer::start(sock.clone(), Arc::clone(&store), HashSet::new(), 0o600).unwrap();
    let _env = EnvRestore::set(Some(&sock), Some("0"));
    assert!(ledger::status(&repo_str).recording);
    assert!(check_fail_closed_gate().is_ok());

    // Stop daemon: status immediately becomes degraded.
    server.shutdown();
    let degraded = ledger::status(&repo_str);
    assert!(!degraded.recording);
    assert!(degraded.degraded);
    assert_eq!(degraded.recording_state, STATE_DEGRADED);
    assert_eq!(degraded.error_code, "audit_daemon_unreachable");

    // Fail-open mode allows gate to pass while degraded.
    assert!(check_fail_closed_gate().is_ok());

    // Fail-closed mode refuses gated operations when daemon is unreachable.
    std::env::set_var(AUDIT_FAIL_CLOSED_ENV, "1");
    let err = check_fail_closed_gate().unwrap_err();
    assert!(err.contains("fail-closed"), "{err}");
}

#[test]
fn export_cursor_gates_retention_pruning_and_preserves_hash_chain() {
    let _guard = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(AuditStore::open(tmp.path().join("storage")).unwrap());
    let sock = tmp.path().join("audit.sock");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let repo_str = repo.to_string_lossy().to_string();

    let server =
        AuditServer::start(sock.clone(), Arc::clone(&store), HashSet::new(), 0o600).unwrap();
    let _env = EnvRestore::set(Some(&sock), None);

    for i in 1..=6 {
        ledger::append(sample_draft(
            &repo_str,
            "git.commit",
            &format!("commit-{i}"),
        ))
        .unwrap();
    }

    // Wait briefly so all 6 rows have ts_utc strictly before now_millis() for older_than_days = 0.
    std::thread::sleep(std::time::Duration::from_millis(5));

    // Space 1 confirmed through event 5; Space 2 confirmed only through event 3.
    ledger::advance_export_cursor(
        &repo_str,
        ExportCursor {
            space_id: "space-1".into(),
            last_event_id: 5,
            last_ulid: None,
            last_ts_utc: None,
            head_seq: 5,
            head_sha256: GENESIS_HASH.into(),
            updated_at: String::new(),
        },
    )
    .unwrap();
    ledger::advance_export_cursor(
        &repo_str,
        ExportCursor {
            space_id: "space-2".into(),
            last_event_id: 3,
            last_ulid: None,
            last_ts_utc: None,
            head_seq: 3,
            head_sha256: GENESIS_HASH.into(),
            updated_at: String::new(),
        },
    )
    .unwrap();

    // Pruning must never delete rows newer than MIN(5, 3) = 3.
    let deleted = ledger::prune_events(&repo_str, 0, 1).unwrap();
    assert_eq!(deleted, 3);

    let remaining = ledger::tail(&repo_str, 0, 20).unwrap();
    let ids: Vec<i64> = remaining.iter().map(|e| e.id).collect();
    assert_eq!(ids, vec![4, 5, 6]);

    // Hash chain remains valid after anchored pruning.
    let chain = AuditClient::new(sock.clone())
        .verify_chain(&repo_str)
        .unwrap();
    assert!(chain.verified, "{:?}", chain.error);
    assert_eq!(chain.checked_rows, 3);

    server.shutdown();
}

#[test]
fn legacy_import_migrates_sqlite_and_detects_tampering() {
    let _guard = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let _env = EnvRestore::set(None, None);
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let repo_str = repo.to_string_lossy().to_string();

    // Populate legacy .devcouncil/ledger.sqlite in local mode.
    for i in 1..=3 {
        ledger::append(sample_draft(&repo_str, "git.commit", &format!("old-{i}"))).unwrap();
    }
    assert!(ledger::ledger_path(&repo_str).exists());

    // Start daemon and run one-time import via RPC.
    let store = Arc::new(AuditStore::open(tmp.path().join("storage")).unwrap());
    let sock = tmp.path().join("audit.sock");
    let server =
        AuditServer::start(sock.clone(), Arc::clone(&store), HashSet::new(), 0o600).unwrap();
    let client = AuditClient::new(sock.clone());

    let report = client.import_legacy(&repo_str, None).unwrap();
    assert_eq!(report.imported, 3);
    assert_eq!(report.skipped, 0);
    assert!(report.chain_verified);

    // Second import is idempotent.
    let report2 = client.import_legacy(&repo_str, None).unwrap();
    assert_eq!(report2.imported, 0);
    assert_eq!(report2.skipped, 3);
    assert!(report2.chain_verified);

    // Tampering with a stored row is caught by verify_chain.
    {
        let db = store.db_path_for_repo(&repo_str);
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute("UPDATE events SET object = 'forged' WHERE id = 2", [])
            .unwrap();
    }
    let verified = client.verify_chain(&repo_str).unwrap();
    assert!(!verified.verified);
    assert!(verified.error.unwrap_or_default().contains("hash mismatch"));

    server.shutdown();
}

#[test]
fn peer_uid_allowlist_rejects_unauthorized_caller() {
    let _guard = env_lock().lock().unwrap_or_else(|e| e.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(AuditStore::open(tmp.path().join("storage")).unwrap());
    let sock = tmp.path().join("audit.sock");

    // Allow only an impossible UID (not our own effective UID).
    let my_uid = unsafe { libc::geteuid() };
    let other_uid = my_uid.wrapping_add(100_000);
    let mut allowed = HashSet::new();
    allowed.insert(other_uid);

    let server = AuditServer::start(sock.clone(), Arc::clone(&store), allowed, 0o600).unwrap();
    let client = AuditClient::new(sock.clone());
    let err = client
        .ping()
        .expect_err("caller UID outside allowlist must be rejected");
    assert!(
        err.code == "unauthorized"
            || err.code == "daemon_io"
            || err.message.contains("not authorized"),
        "unexpected error for unauthorized peer: {err:?}"
    );

    server.shutdown();
}
