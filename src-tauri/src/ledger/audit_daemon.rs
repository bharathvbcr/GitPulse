//! Privilege-separated audit writer daemon (`waylode-auditd`), IPC protocol,
//! client, SHA-256 hash chain, export-cursor table, and legacy ledger importer.
//!
//! # Security boundary
//!
//! When deployed under a dedicated OS service account (e.g. `_waylode_audit`),
//! the daemon owns the storage directory with mode `0o700` and every SQLite
//! ledger file (plus `-wal` and `-shm`) with mode `0o600`. Same-user coding
//! agents running under the developer's OS account cannot read, modify, or
//! unlink the ledger files directly (`EACCES` / `EPERM`).
//!
//! Clients communicate over a local Unix domain socket. Every accepted
//! connection is authenticated using OS peer credentials (`SO_PEERCRED` on
//! Linux, `getpeereid` + `LOCAL_PEERPID` on macOS) against an explicit UID
//! allowlist. The RPC protocol is strictly append-only for standard sessions:
//! arbitrary SQL, row updates, and row deletions are not exposed and any
//! unknown operation or field is rejected (`#[serde(deny_unknown_fields)]`).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{
    canonical_repo, ensure_schema, event_from_row, ids, insert, prepare, redact, write_tx, Draft,
    EventPage, EventQuery, Freshness, LedgerError, LedgerEvent, LedgerStatus, DROPPED_SCOPE,
    PRUNE_BATCH, SCHEMA_VERSION, STATE_DEGRADED, STATE_READABLE, STATE_RECORDING,
};

/// Environment variable pointing Waylode clients to the audit daemon socket.
/// When unset or empty, Waylode operates in local direct-SQLite mode so
/// developer workflows on machines without the privileged service stay intact.
pub const AUDIT_SOCKET_ENV: &str = "WAYLODE_AUDIT_SOCKET";
/// Environment variable overriding the audit daemon's storage directory.
pub const AUDIT_STORAGE_DIR_ENV: &str = "WAYLODE_AUDIT_STORAGE_DIR";
/// Comma-separated list of numeric UIDs permitted to connect to the daemon.
pub const AUDIT_ALLOWED_UIDS_ENV: &str = "WAYLODE_AUDIT_ALLOWED_UIDS";
/// When set to `"1"` or `"true"`, Waylode enforces an enterprise fail-closed
/// policy: tool calls and PTY command submissions are refused if the audit
/// daemon is unreachable.
pub const AUDIT_FAIL_CLOSED_ENV: &str = "WAYLODE_AUDIT_FAIL_CLOSED";

/// Default protected storage directory for the privileged audit daemon.
#[cfg(target_os = "macos")]
pub const DEFAULT_STORAGE_DIR: &str = "/Library/Application Support/Waylode/audit";
#[cfg(not(target_os = "macos"))]
pub const DEFAULT_STORAGE_DIR: &str = "/var/lib/waylode-audit";

/// Default Unix domain socket path for the privileged audit daemon.
pub const DEFAULT_SOCKET_PATH: &str = "/var/run/waylode-audit/audit.sock";

/// Genesis previous-hash value for the first row of a ledger's SHA-256 chain.
pub const GENESIS_HASH: &str = "0000000000000000000000000000000000000000000000000000000000000000";

/// Maximum NDJSON RPC frame size accepted on the daemon socket (2 MiB).
pub const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
/// Default client/server socket I/O timeout.
const IO_TIMEOUT: Duration = Duration::from_secs(5);

/// Additional daemon-owned schema tables created alongside the standard
/// `events` schema inside every daemon-managed SQLite ledger.
const DAEMON_SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS event_hashes (
  event_id   INTEGER PRIMARY KEY,
  prev_hash  TEXT NOT NULL,
  row_hash   TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS daemon_meta (
  key        TEXT PRIMARY KEY,
  value      TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS audit_export_cursors (
  space_id      TEXT PRIMARY KEY,
  last_event_id INTEGER NOT NULL DEFAULT 0,
  last_ulid     TEXT,
  last_ts_utc   TEXT,
  head_seq      INTEGER NOT NULL DEFAULT 0,
  head_sha256   TEXT NOT NULL,
  updated_at    TEXT NOT NULL
);
"#;

/// Per-Space export cursor stored inside the daemon-owned metadata table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportCursor {
    pub space_id: String,
    pub last_event_id: i64,
    #[serde(default)]
    pub last_ulid: Option<String>,
    #[serde(default)]
    pub last_ts_utc: Option<String>,
    pub head_seq: u64,
    pub head_sha256: String,
    #[serde(default)]
    pub updated_at: String,
}

/// Summary returned by [`AuditStore::import_legacy_ledger`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LegacyImportReport {
    pub imported: usize,
    pub skipped: usize,
    pub chain_verified: bool,
    pub tip_hash: String,
}

/// Summary returned by [`AuditStore::verify_hash_chain`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainVerifyReport {
    pub verified: bool,
    pub checked_rows: usize,
    pub tip_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Returns the configured audit daemon socket path if daemon mode is enabled.
pub fn configured_socket_path() -> Option<PathBuf> {
    let raw = std::env::var(AUDIT_SOCKET_ENV).ok()?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(PathBuf::from(trimmed))
    }
}

/// Whether Waylode is currently configured to route ledger I/O through the
/// privilege-separated audit daemon.
pub fn is_daemon_mode_active() -> bool {
    configured_socket_path().is_some()
}

/// Whether enterprise fail-closed mode is enabled.
pub fn is_fail_closed_enabled() -> bool {
    std::env::var(AUDIT_FAIL_CLOSED_ENV)
        .ok()
        .map(|v| {
            let trimmed = v.trim();
            trimmed == "1"
                || trimmed.eq_ignore_ascii_case("true")
                || trimmed.eq_ignore_ascii_case("yes")
        })
        .unwrap_or(false)
}

/// Enforces the enterprise fail-closed policy before a gated operation (MCP
/// tool call or PTY command submission). When daemon mode is inactive or
/// fail-closed is disabled, this returns `Ok(())`. When both are enabled, this
/// pings the audit daemon and refuses the operation if the daemon is
/// unreachable.
pub fn check_fail_closed_gate() -> Result<(), String> {
    let Some(socket) = configured_socket_path() else {
        return Ok(());
    };
    if !is_fail_closed_enabled() {
        return Ok(());
    }
    let client = AuditClient::new(socket);
    client.ping().map(|_| ()).map_err(|e| {
        format!(
            "Audit daemon is unreachable and enterprise fail-closed policy is enforced: {}",
            e.message
        )
    })
}

/// Builds a degraded [`LedgerStatus`] when the audit daemon is configured but
/// unreachable.
pub fn degraded_status(socket_path: &Path, reason: String) -> LedgerStatus {
    LedgerStatus {
        recording: false,
        recording_state: STATE_DEGRADED.to_string(),
        path: socket_path.display().to_string(),
        dropped: 0,
        dropped_scope: DROPPED_SCOPE.to_string(),
        catch_up_failures: 0,
        history_only_bindings: 0,
        history_only_bindings_unknown: false,
        degraded: true,
        error: reason,
        error_code: "audit_daemon_unreachable".to_string(),
        freshness: Freshness::default(),
    }
}

/// All integrity-relevant columns of one `events` row hashed into the
/// daemon's per-row SHA-256 chain.
pub struct RowHashFields<'a> {
    pub ulid: &'a str,
    pub ts_utc: &'a str,
    pub schema_version: i64,
    pub repo_path: &'a str,
    pub worktree_path: Option<&'a str>,
    pub actor_kind: &'a str,
    pub actor_id: Option<&'a str>,
    pub session_id: Option<&'a str>,
    pub task_id: Option<&'a str>,
    pub action: &'a str,
    pub object: Option<&'a str>,
    pub argv_json: Option<&'a str>,
    pub outcome: &'a str,
    pub verdict_json: Option<&'a str>,
    pub before_ref: Option<&'a str>,
    pub after_ref: Option<&'a str>,
    pub duration_ms: Option<i64>,
    pub detail_json: Option<&'a str>,
    pub occurred_at: Option<&'a str>,
    pub reflog_ordinal: Option<i64>,
}

fn update_str(hasher: &mut Sha256, value: &str) {
    hasher.update((value.len() as u64).to_le_bytes());
    hasher.update(value.as_bytes());
}

fn update_opt_str(hasher: &mut Sha256, value: Option<&str>) {
    match value {
        Some(v) => {
            hasher.update([1u8]);
            update_str(hasher, v);
        }
        None => hasher.update([0u8]),
    }
}

fn update_opt_i64(hasher: &mut Sha256, value: Option<i64>) {
    match value {
        Some(v) => {
            hasher.update([1u8]);
            hasher.update(v.to_le_bytes());
        }
        None => hasher.update([0u8]),
    }
}

/// Computes the deterministic SHA-256 hash for one event row chained from
/// `prev_hash`, covering every integrity-relevant column in `events`.
pub fn compute_row_hash(prev_hash: &str, fields: &RowHashFields<'_>) -> String {
    let mut hasher = Sha256::new();
    update_str(&mut hasher, prev_hash);
    update_str(&mut hasher, fields.ulid);
    update_str(&mut hasher, fields.ts_utc);
    hasher.update(fields.schema_version.to_le_bytes());
    update_str(&mut hasher, fields.repo_path);
    update_opt_str(&mut hasher, fields.worktree_path);
    update_str(&mut hasher, fields.actor_kind);
    update_opt_str(&mut hasher, fields.actor_id);
    update_opt_str(&mut hasher, fields.session_id);
    update_opt_str(&mut hasher, fields.task_id);
    update_str(&mut hasher, fields.action);
    update_opt_str(&mut hasher, fields.object);
    update_opt_str(&mut hasher, fields.argv_json);
    update_str(&mut hasher, fields.outcome);
    update_opt_str(&mut hasher, fields.verdict_json);
    update_opt_str(&mut hasher, fields.before_ref);
    update_opt_str(&mut hasher, fields.after_ref);
    update_opt_i64(&mut hasher, fields.duration_ms);
    update_opt_str(&mut hasher, fields.detail_json);
    update_opt_str(&mut hasher, fields.occurred_at);
    update_opt_i64(&mut hasher, fields.reflog_ordinal);
    hex_lower(&hasher.finalize())
}

fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn repo_key_hash(canonical_repo_path: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(canonical_repo_path.as_bytes());
    hex_lower(&hasher.finalize())
}

/// Strictly typed, append-only RPC request envelope. Unknown operations or
/// unexpected fields (such as raw SQL attempts) are rejected by serde.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    Ping {},
    Append {
        draft: Draft,
        #[serde(default)]
        ordinal: i64,
    },
    Query {
        repo_path: String,
        query: EventQuery,
        #[serde(default)]
        max_bytes: Option<usize>,
    },
    Tail {
        repo_path: String,
        cursor: i64,
        limit: u32,
        #[serde(default)]
        newest: bool,
        #[serde(default)]
        max_bytes: Option<usize>,
    },
    LatestCursor {
        repo_path: String,
    },
    Status {
        repo_path: String,
        #[serde(default)]
        readonly: bool,
    },
    GetExportCursor {
        repo_path: String,
        space_id: String,
    },
    AdvanceExportCursor {
        repo_path: String,
        cursor: ExportCursor,
    },
    ListExportCursors {
        repo_path: String,
    },
    Prune {
        repo_path: String,
        older_than_days: u32,
        keep_newest: i64,
    },
    ImportLegacy {
        repo_path: String,
        #[serde(default)]
        legacy_db_path: Option<String>,
    },
    VerifyChain {
        repo_path: String,
    },
}

/// RPC response envelope returned by `waylode-auditd`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Response {
    Pong {
        daemon_pid: u32,
        daemon_uid: u32,
    },
    Appended {
        id: i64,
        row_hash: String,
    },
    QueryPage {
        page: Option<EventPage>,
    },
    TailPage {
        events: Option<Vec<LedgerEvent>>,
        truncated: bool,
    },
    Cursor {
        id: i64,
    },
    Status {
        status: Box<LedgerStatus>,
    },
    ExportCursor {
        cursor: Option<ExportCursor>,
    },
    ExportCursors {
        cursors: Vec<ExportCursor>,
    },
    Pruned {
        deleted: usize,
    },
    Imported {
        report: LegacyImportReport,
    },
    ChainVerified {
        report: ChainVerifyReport,
    },
    Error {
        code: String,
        message: String,
    },
}

/// Daemon-owned SQLite ledger store enforcing `0o700` directory and `0o600`
/// file permissions, per-row SHA-256 hash chaining, and export-cursor-safe
/// retention pruning.
pub struct AuditStore {
    storage_dir: PathBuf,
    ledgers_dir: PathBuf,
    conns: Mutex<HashMap<String, Arc<Mutex<Connection>>>>,
}

impl AuditStore {
    /// Initializes a protected audit store at `storage_dir`, enforcing `0o700`
    /// permissions on both `storage_dir` and `<storage_dir>/ledgers`.
    pub fn open(storage_dir: PathBuf) -> Result<Self, LedgerError> {
        let ledgers_dir = storage_dir.join("ledgers");
        std::fs::create_dir_all(&ledgers_dir).map_err(|e| {
            LedgerError::new(
                "storage_dir_failed",
                format!("create {}: {e}", ledgers_dir.display()),
            )
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&storage_dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| {
                    LedgerError::new(
                        "permissions_failed",
                        format!("chmod 0700 {}: {e}", storage_dir.display()),
                    )
                })?;
            std::fs::set_permissions(&ledgers_dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| {
                    LedgerError::new(
                        "permissions_failed",
                        format!("chmod 0700 {}: {e}", ledgers_dir.display()),
                    )
                })?;
        }
        Ok(Self {
            storage_dir,
            ledgers_dir,
            conns: Mutex::new(HashMap::new()),
        })
    }

    pub fn storage_dir(&self) -> &Path {
        &self.storage_dir
    }

    /// Resolves the daemon-owned SQLite path for `repo_path`.
    pub fn db_path_for_repo(&self, repo_path: &str) -> PathBuf {
        let canonical = canonical_repo(repo_path);
        let key = repo_key_hash(&canonical);
        self.ledgers_dir.join(format!("{key}.sqlite"))
    }

    fn open_repo_conn(
        &self,
        repo_path: &str,
        create: bool,
    ) -> Result<Option<Arc<Mutex<Connection>>>, LedgerError> {
        let canonical = canonical_repo(repo_path);
        let db_path = self.db_path_for_repo(&canonical);
        {
            let guard = self
                .conns
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(conn) = guard.get(&canonical) {
                return Ok(Some(Arc::clone(conn)));
            }
        }
        if !create && !db_path.exists() {
            return Ok(None);
        }

        if !db_path.exists() {
            let mut options = std::fs::OpenOptions::new();
            options.create_new(true).write(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            match options.open(&db_path) {
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    return Err(LedgerError::new(
                        "open_failed",
                        format!("precreate {}: {e}", db_path.display()),
                    ));
                }
            }
        }
        #[cfg(unix)]
        secure_daemon_db_files(&db_path)?;

        let conn = Connection::open(&db_path)
            .map_err(|e| LedgerError::new("open_failed", format!("{}: {e}", db_path.display())))?;
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|e| LedgerError::new("open_failed", e.to_string()))?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
            .map_err(|e| LedgerError::new("open_failed", e.to_string()))?;
        ensure_schema(&conn, &db_path)?;
        conn.execute_batch(DAEMON_SCHEMA)
            .map_err(|e| LedgerError::new("schema_failed", e.to_string()))?;
        #[cfg(unix)]
        secure_daemon_db_files(&db_path)?;

        let arc = Arc::new(Mutex::new(conn));
        let mut guard = self
            .conns
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.entry(canonical).or_insert_with(|| Arc::clone(&arc));
        Ok(Some(Arc::clone(entry)))
    }

    fn with_repo_conn<T>(
        &self,
        repo_path: &str,
        create: bool,
        f: impl FnOnce(&Connection) -> Result<T, LedgerError>,
    ) -> Result<Option<T>, LedgerError> {
        let Some(arc) = self.open_repo_conn(repo_path, create)? else {
            return Ok(None);
        };
        let guard = arc
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&guard).map(Some)
    }

    /// Appends one event inside the daemon, redacting prior to persistence and
    /// extending the per-row SHA-256 hash chain atomically.
    pub fn append(&self, draft: &Draft, ordinal: i64) -> Result<(i64, String), LedgerError> {
        let mut prepared = prepare(draft)?;
        if prepared.reflog_ordinal.is_some() {
            prepared.reflog_ordinal = Some(ordinal);
        }
        let result = self.with_repo_conn(&draft.repo_path, true, |conn| {
            let failed = |e: rusqlite::Error| LedgerError::new("insert_failed", e.to_string());
            let tx = write_tx(conn).map_err(failed)?;
            let prev_hash = latest_row_hash(&tx)?;
            let id = insert(&tx, &prepared)?;
            let row_hash = compute_row_hash(
                &prev_hash,
                &RowHashFields {
                    ulid: &prepared.ulid,
                    ts_utc: &prepared.ts,
                    schema_version: SCHEMA_VERSION,
                    repo_path: &prepared.repo_path,
                    worktree_path: prepared.worktree_path.as_deref(),
                    actor_kind: prepared.actor_kind,
                    actor_id: prepared.actor_id.as_deref(),
                    session_id: prepared.session_id.as_deref(),
                    task_id: prepared.task_id.as_deref(),
                    action: &prepared.action,
                    object: prepared.object.as_deref(),
                    argv_json: prepared.argv.as_deref(),
                    outcome: prepared.outcome,
                    verdict_json: prepared.verdict.as_deref(),
                    before_ref: prepared.before_ref.as_deref(),
                    after_ref: prepared.after_ref.as_deref(),
                    duration_ms: prepared.duration_ms,
                    detail_json: prepared.detail.as_deref(),
                    occurred_at: prepared.occurred_at.as_deref(),
                    reflog_ordinal: prepared.reflog_ordinal,
                },
            );
            tx.execute(
                "INSERT INTO event_hashes (event_id, prev_hash, row_hash) VALUES (?1, ?2, ?3)",
                params![id, prev_hash, row_hash],
            )
            .map_err(failed)?;
            tx.commit().map_err(failed)?;
            Ok((id, row_hash))
        })?;
        result.ok_or_else(|| LedgerError::new("open_failed", "failed to open daemon ledger"))
    }

    /// Structured filtered query over the daemon's ledger.
    pub fn query(
        &self,
        repo_path: &str,
        query: &EventQuery,
        max_bytes: Option<usize>,
    ) -> Result<Option<EventPage>, LedgerError> {
        let limit = query.limit.clamp(1, 1000);
        let canonical = canonical_repo(repo_path);
        self.with_repo_conn(&canonical, false, |conn| {
            let since = query.since_plan(conn, limit)?;
            let (sql, values) = query.sql(limit + 1, since);
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| LedgerError::new("prepare_failed", e.to_string()))?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(values), event_from_row)
                .map_err(|e| LedgerError::new("query_failed", e.to_string()))?;
            let mut events = rows
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| LedgerError::new("row_failed", e.to_string()))?;
            let more = events.len() > limit as usize;
            events.truncate(limit as usize);
            for event in &mut events {
                event.repo_path.clone_from(&canonical);
            }
            Ok(apply_page_budget(events, more, max_bytes))
        })
    }

    /// Cursor-based tail over the daemon's ledger.
    pub fn tail(
        &self,
        repo_path: &str,
        cursor: i64,
        limit: u32,
        newest: bool,
        max_bytes: Option<usize>,
    ) -> Result<Option<(Vec<LedgerEvent>, bool)>, LedgerError> {
        let limit = limit.clamp(1, 1000);
        let canonical = canonical_repo(repo_path);
        self.with_repo_conn(&canonical, false, |conn| {
            let order = if newest { "DESC" } else { "ASC" };
            let sql = format!(
                "SELECT id, ulid, ts_utc, schema_version, repo_path, worktree_path,
                        actor_kind, actor_id, session_id, task_id, action, object,
                        argv_json, outcome, verdict_json, before_ref, after_ref,
                        duration_ms, detail_json
                 FROM events WHERE id > ?1 ORDER BY id {order} LIMIT ?2"
            );
            let mut stmt = conn
                .prepare(&sql)
                .map_err(|e| LedgerError::new("prepare_failed", e.to_string()))?;
            let rows = stmt
                .query_map(params![cursor, i64::from(limit)], event_from_row)
                .map_err(|e| LedgerError::new("query_failed", e.to_string()))?;
            let mut events = rows
                .collect::<Result<Vec<_>, _>>()
                .map_err(|e| LedgerError::new("row_failed", e.to_string()))?;
            if newest {
                events.reverse();
            }
            for event in &mut events {
                event.repo_path.clone_from(&canonical);
            }
            let page = apply_page_budget(events, false, max_bytes);
            Ok((page.events, page.byte_capped))
        })
    }

    /// Returns the highest event cursor id for `repo_path`, or 0 when empty.
    pub fn latest_cursor(&self, repo_path: &str) -> Result<i64, LedgerError> {
        let res = self.with_repo_conn(repo_path, false, |conn| {
            conn.query_row("SELECT COALESCE(MAX(id), 0) FROM events", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(|e| LedgerError::new("query_failed", e.to_string()))
        })?;
        Ok(res.unwrap_or(0))
    }

    /// Returns the daemon's [`LedgerStatus`] for `repo_path`.
    pub fn status(&self, repo_path: &str, readonly: bool) -> LedgerStatus {
        let db_path = self.db_path_for_repo(repo_path);
        match self.open_repo_conn(repo_path, !readonly) {
            Ok(Some(_)) => LedgerStatus {
                recording: !readonly,
                recording_state: if readonly {
                    STATE_READABLE
                } else {
                    STATE_RECORDING
                }
                .to_string(),
                path: db_path.display().to_string(),
                dropped: 0,
                dropped_scope: DROPPED_SCOPE.to_string(),
                catch_up_failures: 0,
                history_only_bindings: 0,
                history_only_bindings_unknown: false,
                degraded: false,
                error: String::new(),
                error_code: String::new(),
                freshness: Freshness::default(),
            },
            Ok(None) => LedgerStatus {
                recording: false,
                recording_state: super::STATE_UNKNOWN.to_string(),
                path: db_path.display().to_string(),
                dropped: 0,
                dropped_scope: DROPPED_SCOPE.to_string(),
                catch_up_failures: 0,
                history_only_bindings: 0,
                history_only_bindings_unknown: false,
                degraded: false,
                error: "no ledger in this repository yet; nothing has been recorded".to_string(),
                error_code: "not_initialised".to_string(),
                freshness: Freshness::default(),
            },
            Err(e) => LedgerStatus {
                recording: false,
                recording_state: STATE_DEGRADED.to_string(),
                path: db_path.display().to_string(),
                dropped: 0,
                dropped_scope: DROPPED_SCOPE.to_string(),
                catch_up_failures: 0,
                history_only_bindings: 0,
                history_only_bindings_unknown: false,
                degraded: true,
                error: e.message,
                error_code: e.code.to_string(),
                freshness: Freshness::default(),
            },
        }
    }

    /// Reads one Space's confirmed export cursor from the daemon-owned table.
    pub fn get_export_cursor(
        &self,
        repo_path: &str,
        space_id: &str,
    ) -> Result<Option<ExportCursor>, LedgerError> {
        let res = self.with_repo_conn(repo_path, false, |conn| {
            get_export_cursor_on_conn(conn, space_id)
        })?;
        Ok(res.flatten())
    }

    /// Lists all Space export cursors registered for `repo_path`.
    pub fn list_export_cursors(&self, repo_path: &str) -> Result<Vec<ExportCursor>, LedgerError> {
        let res = self.with_repo_conn(repo_path, false, list_export_cursors_on_conn)?;
        Ok(res.unwrap_or_default())
    }

    /// Monotonically advances a Space's confirmed export cursor.
    pub fn advance_export_cursor(
        &self,
        repo_path: &str,
        cursor: &ExportCursor,
    ) -> Result<ExportCursor, LedgerError> {
        let res = self.with_repo_conn(repo_path, true, |conn| {
            advance_export_cursor_on_conn(conn, cursor)
        })?;
        res.ok_or_else(|| LedgerError::new("open_failed", "failed to open daemon ledger"))
    }

    /// Retention pruning gated on all configured Space export cursors.
    /// Never deletes any row with `id > MIN(last_event_id)` across
    /// `audit_export_cursors`, never deletes the newest `keep_newest` events,
    /// and never deletes `worktree.bind` / `worktree.unbind` rows.
    pub fn prune_events(
        &self,
        repo_path: &str,
        older_than_days: u32,
        keep_newest: i64,
    ) -> Result<usize, LedgerError> {
        let res = self.with_repo_conn(repo_path, false, |conn| {
            prune_events_on_conn(conn, older_than_days, keep_newest, true)
        })?;
        Ok(res.unwrap_or(0))
    }

    /// One-time idempotent import of a legacy `<repo>/.devcouncil/ledger.sqlite`
    /// file into the daemon store, building and verifying the SHA-256 hash chain.
    pub fn import_legacy_ledger(
        &self,
        repo_path: &str,
        legacy_db_path: Option<&Path>,
    ) -> Result<LegacyImportReport, LedgerError> {
        let canonical = canonical_repo(repo_path);
        let source_path = legacy_db_path
            .map(Path::to_path_buf)
            .unwrap_or_else(|| super::ledger_path(&canonical));
        if !source_path.exists() {
            return Err(LedgerError::new(
                "legacy_not_found",
                format!("legacy ledger not found: {}", source_path.display()),
            ));
        }
        let src_conn = Connection::open_with_flags(
            &source_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| {
            LedgerError::new(
                "legacy_open_failed",
                format!("open {}: {e}", source_path.display()),
            )
        })?;

        let mut stmt = src_conn
            .prepare(
                "SELECT ulid, ts_utc, schema_version, repo_path, worktree_path,
                        actor_kind, actor_id, session_id, task_id, action, object,
                        argv_json, outcome, verdict_json, before_ref, after_ref,
                        duration_ms, detail_json, occurred_at, reflog_ordinal
                 FROM events ORDER BY id ASC",
            )
            .map_err(|e| LedgerError::new("legacy_query_failed", e.to_string()))?;

        #[allow(clippy::type_complexity)]
        let legacy_rows: Vec<(
            String,
            String,
            i64,
            String,
            Option<String>,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            String,
            Option<String>,
            Option<String>,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<i64>,
            Option<String>,
            Option<String>,
            Option<i64>,
        )> = stmt
            .query_map([], |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                    row.get(7)?,
                    row.get(8)?,
                    row.get(9)?,
                    row.get(10)?,
                    row.get(11)?,
                    row.get(12)?,
                    row.get(13)?,
                    row.get(14)?,
                    row.get(15)?,
                    row.get(16)?,
                    row.get(17)?,
                    row.get(18)?,
                    row.get(19)?,
                ))
            })
            .map_err(|e| LedgerError::new("legacy_query_failed", e.to_string()))?
            .collect::<Result<_, _>>()
            .map_err(|e| LedgerError::new("legacy_row_failed", e.to_string()))?;

        let (imported, skipped) = self
            .with_repo_conn(&canonical, true, |dst| {
                let failed = |e: rusqlite::Error| LedgerError::new("import_failed", e.to_string());
                let tx = write_tx(dst).map_err(failed)?;
                let mut prev_hash = latest_row_hash(&tx)?;
                let mut imported = 0usize;
                let mut skipped = 0usize;

                for (
                    ulid,
                    ts_utc,
                    schema_version,
                    row_repo_path,
                    worktree_path,
                    actor_kind,
                    actor_id,
                    session_id,
                    task_id,
                    action,
                    object,
                    argv_json,
                    outcome,
                    verdict_json,
                    before_ref,
                    after_ref,
                    duration_ms,
                    detail_json,
                    occurred_at,
                    reflog_ordinal,
                ) in legacy_rows
                {
                    let exists: bool = tx
                        .query_row(
                            "SELECT 1 FROM events WHERE ulid = ?1 LIMIT 1",
                            params![ulid],
                            |_| Ok(true),
                        )
                        .optional()
                        .map_err(failed)?
                        .unwrap_or(false);
                    if exists {
                        skipped += 1;
                        continue;
                    }
                    let redacted_repo = redact::text(&row_repo_path);
                    let redacted_wt = worktree_path.as_deref().map(redact::text);
                    let redacted_actor = actor_id.as_deref().map(redact::text);
                    let redacted_session = session_id.as_deref().map(redact::text);
                    let redacted_task = task_id.as_deref().map(redact::text);
                    let redacted_action = redact::text(&action);
                    let redacted_obj = object.as_deref().map(redact::text);
                    let redacted_argv = argv_json.as_deref().map(redact::text);
                    let redacted_verdict = verdict_json.as_deref().map(redact::text);
                    let redacted_before = before_ref.as_deref().map(redact::text);
                    let redacted_after = after_ref.as_deref().map(redact::text);
                    let redacted_detail = detail_json.as_deref().map(redact::text);

                    tx.execute(
                        "INSERT INTO events (
                            ulid, ts_utc, schema_version, repo_path, worktree_path,
                            actor_kind, actor_id, session_id, task_id, action, object,
                            argv_json, outcome, verdict_json, before_ref, after_ref,
                            duration_ms, detail_json, occurred_at, reflog_ordinal
                        ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20)",
                        params![
                            ulid,
                            ts_utc,
                            schema_version,
                            redacted_repo,
                            redacted_wt,
                            actor_kind,
                            redacted_actor,
                            redacted_session,
                            redacted_task,
                            redacted_action,
                            redacted_obj,
                            redacted_argv,
                            outcome,
                            redacted_verdict,
                            redacted_before,
                            redacted_after,
                            duration_ms,
                            redacted_detail,
                            occurred_at,
                            reflog_ordinal,
                        ],
                    )
                    .map_err(failed)?;
                    let id = tx.last_insert_rowid();
                    let row_hash = compute_row_hash(
                        &prev_hash,
                        &RowHashFields {
                            ulid: &ulid,
                            ts_utc: &ts_utc,
                            schema_version,
                            repo_path: &redacted_repo,
                            worktree_path: redacted_wt.as_deref(),
                            actor_kind: &actor_kind,
                            actor_id: redacted_actor.as_deref(),
                            session_id: redacted_session.as_deref(),
                            task_id: redacted_task.as_deref(),
                            action: &redacted_action,
                            object: redacted_obj.as_deref(),
                            argv_json: redacted_argv.as_deref(),
                            outcome: &outcome,
                            verdict_json: redacted_verdict.as_deref(),
                            before_ref: redacted_before.as_deref(),
                            after_ref: redacted_after.as_deref(),
                            duration_ms,
                            detail_json: redacted_detail.as_deref(),
                            occurred_at: occurred_at.as_deref(),
                            reflog_ordinal,
                        },
                    );
                    tx.execute(
                        "INSERT INTO event_hashes (event_id, prev_hash, row_hash) VALUES (?1, ?2, ?3)",
                        params![id, prev_hash, row_hash],
                    )
                    .map_err(failed)?;
                    prev_hash = row_hash;
                    imported += 1;
                }
                tx.commit().map_err(failed)?;
                Ok((imported, skipped))
            })?
            .ok_or_else(|| LedgerError::new("open_failed", "failed to open daemon ledger"))?;

        let verified = self.verify_hash_chain(&canonical)?;
        Ok(LegacyImportReport {
            imported,
            skipped,
            chain_verified: verified.verified,
            tip_hash: verified.tip_hash,
        })
    }

    /// Verifies the SHA-256 hash chain for every surviving event row in
    /// `repo_path`'s daemon-managed ledger.
    pub fn verify_hash_chain(&self, repo_path: &str) -> Result<ChainVerifyReport, LedgerError> {
        let res = self.with_repo_conn(repo_path, false, |conn| {
            let failed = |e: rusqlite::Error| LedgerError::new("verify_failed", e.to_string());
            let anchor_hash: Option<String> = conn
                .query_row(
                    "SELECT value FROM daemon_meta WHERE key = 'chain_anchor_hash'",
                    [],
                    |row| row.get(0),
                )
                .optional()
                .map_err(failed)?;
            let mut expected_prev = anchor_hash.unwrap_or_else(|| GENESIS_HASH.to_string());

            let mut stmt = conn
                .prepare(
                    "SELECT e.id, e.ulid, e.ts_utc, e.schema_version, e.repo_path,
                            e.worktree_path, e.actor_kind, e.actor_id, e.session_id,
                            e.task_id, e.action, e.object, e.argv_json, e.outcome,
                            e.verdict_json, e.before_ref, e.after_ref, e.duration_ms,
                            e.detail_json, e.occurred_at, e.reflog_ordinal,
                            h.prev_hash, h.row_hash
                     FROM events e
                     LEFT JOIN event_hashes h ON h.event_id = e.id
                     ORDER BY e.id ASC",
                )
                .map_err(failed)?;
            struct VerifyRow {
                id: i64,
                ulid: String,
                ts_utc: String,
                schema_version: i64,
                repo_path: String,
                worktree_path: Option<String>,
                actor_kind: String,
                actor_id: Option<String>,
                session_id: Option<String>,
                task_id: Option<String>,
                action: String,
                object: Option<String>,
                argv_json: Option<String>,
                outcome: String,
                verdict_json: Option<String>,
                before_ref: Option<String>,
                after_ref: Option<String>,
                duration_ms: Option<i64>,
                detail_json: Option<String>,
                occurred_at: Option<String>,
                reflog_ordinal: Option<i64>,
                stored_prev: Option<String>,
                stored_hash: Option<String>,
            }
            let rows = stmt
                .query_map([], |row| {
                    Ok(VerifyRow {
                        id: row.get(0)?,
                        ulid: row.get(1)?,
                        ts_utc: row.get(2)?,
                        schema_version: row.get(3)?,
                        repo_path: row.get(4)?,
                        worktree_path: row.get(5)?,
                        actor_kind: row.get(6)?,
                        actor_id: row.get(7)?,
                        session_id: row.get(8)?,
                        task_id: row.get(9)?,
                        action: row.get(10)?,
                        object: row.get(11)?,
                        argv_json: row.get(12)?,
                        outcome: row.get(13)?,
                        verdict_json: row.get(14)?,
                        before_ref: row.get(15)?,
                        after_ref: row.get(16)?,
                        duration_ms: row.get(17)?,
                        detail_json: row.get(18)?,
                        occurred_at: row.get(19)?,
                        reflog_ordinal: row.get(20)?,
                        stored_prev: row.get(21)?,
                        stored_hash: row.get(22)?,
                    })
                })
                .map_err(failed)?;

            let mut checked = 0usize;
            for item in rows {
                let row = item.map_err(failed)?;
                let id = row.id;
                let (Some(stored_prev), Some(stored_hash)) = (row.stored_prev, row.stored_hash)
                else {
                    return Ok(ChainVerifyReport {
                        verified: false,
                        checked_rows: checked,
                        tip_hash: expected_prev,
                        error: Some(format!("event id {id} is missing an event_hashes entry")),
                    });
                };
                if stored_prev != expected_prev {
                    return Ok(ChainVerifyReport {
                        verified: false,
                        checked_rows: checked,
                        tip_hash: expected_prev.clone(),
                        error: Some(format!(
                            "hash chain break at event id {id}: expected prev_hash {expected_prev}, found {stored_prev}"
                        )),
                    });
                }
                let recomputed = compute_row_hash(
                    &stored_prev,
                    &RowHashFields {
                        ulid: &row.ulid,
                        ts_utc: &row.ts_utc,
                        schema_version: row.schema_version,
                        repo_path: &row.repo_path,
                        worktree_path: row.worktree_path.as_deref(),
                        actor_kind: &row.actor_kind,
                        actor_id: row.actor_id.as_deref(),
                        session_id: row.session_id.as_deref(),
                        task_id: row.task_id.as_deref(),
                        action: &row.action,
                        object: row.object.as_deref(),
                        argv_json: row.argv_json.as_deref(),
                        outcome: &row.outcome,
                        verdict_json: row.verdict_json.as_deref(),
                        before_ref: row.before_ref.as_deref(),
                        after_ref: row.after_ref.as_deref(),
                        duration_ms: row.duration_ms,
                        detail_json: row.detail_json.as_deref(),
                        occurred_at: row.occurred_at.as_deref(),
                        reflog_ordinal: row.reflog_ordinal,
                    },
                );
                if recomputed != stored_hash {
                    return Ok(ChainVerifyReport {
                        verified: false,
                        checked_rows: checked,
                        tip_hash: expected_prev,
                        error: Some(format!(
                            "hash mismatch at event id {id}: expected {recomputed}, stored {stored_hash}"
                        )),
                    });
                }
                expected_prev = stored_hash;
                checked += 1;
            }
            Ok(ChainVerifyReport {
                verified: true,
                checked_rows: checked,
                tip_hash: expected_prev,
                error: None,
            })
        })?;
        Ok(res.unwrap_or(ChainVerifyReport {
            verified: true,
            checked_rows: 0,
            tip_hash: GENESIS_HASH.to_string(),
            error: None,
        }))
    }

    /// Dispatches one validated RPC [`Request`] and returns a [`Response`].
    pub fn handle_request(&self, req: Request) -> Response {
        match req {
            Request::Ping {} => Response::Pong {
                daemon_pid: std::process::id(),
                daemon_uid: current_uid(),
            },
            Request::Append { draft, ordinal } => match self.append(&draft, ordinal) {
                Ok((id, row_hash)) => Response::Appended { id, row_hash },
                Err(e) => Response::Error {
                    code: e.code.to_string(),
                    message: e.message,
                },
            },
            Request::Query {
                repo_path,
                query,
                max_bytes,
            } => match self.query(&repo_path, &query, max_bytes) {
                Ok(page) => Response::QueryPage { page },
                Err(e) => Response::Error {
                    code: e.code.to_string(),
                    message: e.message,
                },
            },
            Request::Tail {
                repo_path,
                cursor,
                limit,
                newest,
                max_bytes,
            } => match self.tail(&repo_path, cursor, limit, newest, max_bytes) {
                Ok(Some((events, truncated))) => Response::TailPage {
                    events: Some(events),
                    truncated,
                },
                Ok(None) => Response::TailPage {
                    events: None,
                    truncated: false,
                },
                Err(e) => Response::Error {
                    code: e.code.to_string(),
                    message: e.message,
                },
            },
            Request::LatestCursor { repo_path } => match self.latest_cursor(&repo_path) {
                Ok(id) => Response::Cursor { id },
                Err(e) => Response::Error {
                    code: e.code.to_string(),
                    message: e.message,
                },
            },
            Request::Status {
                repo_path,
                readonly,
            } => Response::Status {
                status: Box::new(self.status(&repo_path, readonly)),
            },
            Request::GetExportCursor {
                repo_path,
                space_id,
            } => match self.get_export_cursor(&repo_path, &space_id) {
                Ok(cursor) => Response::ExportCursor { cursor },
                Err(e) => Response::Error {
                    code: e.code.to_string(),
                    message: e.message,
                },
            },
            Request::AdvanceExportCursor { repo_path, cursor } => {
                match self.advance_export_cursor(&repo_path, &cursor) {
                    Ok(saved) => Response::ExportCursor {
                        cursor: Some(saved),
                    },
                    Err(e) => Response::Error {
                        code: e.code.to_string(),
                        message: e.message,
                    },
                }
            }
            Request::ListExportCursors { repo_path } => {
                match self.list_export_cursors(&repo_path) {
                    Ok(cursors) => Response::ExportCursors { cursors },
                    Err(e) => Response::Error {
                        code: e.code.to_string(),
                        message: e.message,
                    },
                }
            }
            Request::Prune {
                repo_path,
                older_than_days,
                keep_newest,
            } => match self.prune_events(&repo_path, older_than_days, keep_newest) {
                Ok(deleted) => Response::Pruned { deleted },
                Err(e) => Response::Error {
                    code: e.code.to_string(),
                    message: e.message,
                },
            },
            Request::ImportLegacy {
                repo_path,
                legacy_db_path,
            } => match self
                .import_legacy_ledger(&repo_path, legacy_db_path.as_deref().map(Path::new))
            {
                Ok(report) => Response::Imported { report },
                Err(e) => Response::Error {
                    code: e.code.to_string(),
                    message: e.message,
                },
            },
            Request::VerifyChain { repo_path } => match self.verify_hash_chain(&repo_path) {
                Ok(report) => Response::ChainVerified { report },
                Err(e) => Response::Error {
                    code: e.code.to_string(),
                    message: e.message,
                },
            },
        }
    }
}

fn latest_row_hash(conn: &Connection) -> Result<String, LedgerError> {
    let failed = |e: rusqlite::Error| LedgerError::new("query_failed", e.to_string());
    let tip: Option<String> = conn
        .query_row(
            "SELECT row_hash FROM event_hashes ORDER BY event_id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(failed)?;
    if let Some(tip) = tip {
        return Ok(tip);
    }
    let anchor: Option<String> = conn
        .query_row(
            "SELECT value FROM daemon_meta WHERE key = 'chain_anchor_hash'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(failed)?;
    Ok(anchor.unwrap_or_else(|| GENESIS_HASH.to_string()))
}

#[cfg(unix)]
fn secure_daemon_db_files(db_path: &Path) -> Result<(), LedgerError> {
    use std::os::unix::fs::PermissionsExt;
    for suffix in ["", "-wal", "-shm"] {
        let p = if suffix.is_empty() {
            db_path.to_path_buf()
        } else {
            PathBuf::from(format!("{}{suffix}", db_path.display()))
        };
        if p.exists() {
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).map_err(|e| {
                LedgerError::new(
                    "permissions_failed",
                    format!("chmod 0600 {}: {e}", p.display()),
                )
            })?;
        }
    }
    Ok(())
}

fn apply_page_budget(events: Vec<LedgerEvent>, more: bool, max_bytes: Option<usize>) -> EventPage {
    let Some(budget) = max_bytes else {
        return EventPage {
            events,
            byte_capped: false,
            more,
            verdict_cuts: std::collections::BTreeMap::new(),
        };
    };
    let mut kept = Vec::new();
    let mut used = 0usize;
    let mut byte_capped = false;
    let mut verdict_cuts = std::collections::BTreeMap::new();
    for event in events {
        let (bounded, cut) = event.bounded_recorded();
        let size = serde_json::to_vec(&bounded).map(|v| v.len()).unwrap_or(0);
        if !kept.is_empty() && used.saturating_add(size) > budget {
            byte_capped = true;
            break;
        }
        if let Some(cut) = cut {
            verdict_cuts.insert(bounded.id, cut);
        }
        used = used.saturating_add(size);
        kept.push(bounded);
    }
    EventPage {
        events: kept,
        byte_capped,
        more,
        verdict_cuts,
    }
}

/// Shared export cursor helpers usable on both daemon-owned and local SQLite
/// ledger connections.
pub(crate) fn get_export_cursor_on_conn(
    conn: &Connection,
    space_id: &str,
) -> Result<Option<ExportCursor>, LedgerError> {
    let failed = |e: rusqlite::Error| LedgerError::new("query_failed", e.to_string());
    conn.query_row(
        "SELECT space_id, last_event_id, last_ulid, last_ts_utc, head_seq, head_sha256, updated_at
         FROM audit_export_cursors WHERE space_id = ?1",
        params![space_id],
        |row| {
            Ok(ExportCursor {
                space_id: row.get(0)?,
                last_event_id: row.get(1)?,
                last_ulid: row.get(2)?,
                last_ts_utc: row.get(3)?,
                head_seq: row.get::<_, i64>(4)?.max(0) as u64,
                head_sha256: row.get(5)?,
                updated_at: row.get(6)?,
            })
        },
    )
    .optional()
    .map_err(failed)
}

pub(crate) fn list_export_cursors_on_conn(
    conn: &Connection,
) -> Result<Vec<ExportCursor>, LedgerError> {
    let failed = |e: rusqlite::Error| LedgerError::new("query_failed", e.to_string());
    let mut stmt = conn
        .prepare(
            "SELECT space_id, last_event_id, last_ulid, last_ts_utc, head_seq, head_sha256, updated_at
             FROM audit_export_cursors ORDER BY space_id ASC",
        )
        .map_err(failed)?;
    let rows = stmt
        .query_map([], |row| {
            Ok(ExportCursor {
                space_id: row.get(0)?,
                last_event_id: row.get(1)?,
                last_ulid: row.get(2)?,
                last_ts_utc: row.get(3)?,
                head_seq: row.get::<_, i64>(4)?.max(0) as u64,
                head_sha256: row.get(5)?,
                updated_at: row.get(6)?,
            })
        })
        .map_err(failed)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(failed)
}

pub(crate) fn advance_export_cursor_on_conn(
    conn: &Connection,
    cursor: &ExportCursor,
) -> Result<ExportCursor, LedgerError> {
    if cursor.space_id.trim().is_empty() {
        return Err(LedgerError::new("invalid_cursor", "space_id is empty"));
    }
    let failed = |e: rusqlite::Error| LedgerError::new("cursor_update_failed", e.to_string());
    let tx = write_tx(conn).map_err(failed)?;
    if let Some(existing) = get_export_cursor_on_conn(&tx, &cursor.space_id)? {
        if cursor.last_event_id < existing.last_event_id || cursor.head_seq < existing.head_seq {
            return Err(LedgerError::new(
                "cursor_regression",
                format!(
                    "export cursor for space '{}' cannot move backwards (event {} < {} or seq {} < {})",
                    cursor.space_id,
                    cursor.last_event_id,
                    existing.last_event_id,
                    cursor.head_seq,
                    existing.head_seq
                ),
            ));
        }
    }
    let now = ids::iso8601_utc(ids::now_millis());
    let updated_at = if cursor.updated_at.trim().is_empty() {
        now
    } else {
        cursor.updated_at.clone()
    };
    let head_seq_i64 = i64::try_from(cursor.head_seq).unwrap_or(i64::MAX);
    tx.execute(
        "INSERT INTO audit_export_cursors (
             space_id, last_event_id, last_ulid, last_ts_utc, head_seq, head_sha256, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(space_id) DO UPDATE SET
             last_event_id = excluded.last_event_id,
             last_ulid     = excluded.last_ulid,
             last_ts_utc   = excluded.last_ts_utc,
             head_seq      = excluded.head_seq,
             head_sha256   = excluded.head_sha256,
             updated_at    = excluded.updated_at",
        params![
            cursor.space_id,
            cursor.last_event_id,
            cursor.last_ulid,
            cursor.last_ts_utc,
            head_seq_i64,
            cursor.head_sha256,
            updated_at,
        ],
    )
    .map_err(failed)?;
    tx.commit().map_err(failed)?;
    Ok(ExportCursor {
        updated_at,
        ..cursor.clone()
    })
}

/// Export-cursor-gated retention pruning shared by both the daemon store and
/// local SQLite mode. Never deletes any event with `id > MIN(last_event_id)`
/// across all configured Spaces in `audit_export_cursors`.
pub(crate) fn prune_events_on_conn(
    conn: &Connection,
    older_than_days: u32,
    keep_newest: i64,
    update_hash_anchor: bool,
) -> Result<usize, LedgerError> {
    let keep_newest = keep_newest.max(1);
    let age_ms = u64::from(older_than_days).saturating_mul(86_400_000);
    let cutoff = ids::iso8601_utc(ids::now_millis().saturating_sub(age_ms));
    let failed = |e: rusqlite::Error| LedgerError::new("prune_failed", e.to_string());
    let tx = write_tx(conn).map_err(failed)?;

    // Check minimum confirmed export cursor across all configured Spaces.
    // If any Space export target is registered, never prune rows newer than
    // the slowest Space's confirmed watermark.
    let min_exported_id: Option<i64> = tx
        .query_row(
            "SELECT MIN(last_event_id) FROM audit_export_cursors",
            [],
            |row| row.get(0),
        )
        .map_err(failed)?;

    let max_id: i64 = tx
        .query_row("SELECT COALESCE(MAX(id), 0) FROM events", [], |row| {
            row.get(0)
        })
        .map_err(failed)?;
    let retention_ceiling = max_id.saturating_sub(keep_newest);
    let effective_ceiling = match min_exported_id {
        Some(exported_watermark) => retention_ceiling.min(exported_watermark),
        None => retention_ceiling,
    };
    if effective_ceiling <= 0 {
        tx.commit().map_err(failed)?;
        return Ok(0);
    }

    let mut stmt = tx
        .prepare(
            "SELECT id FROM events
             WHERE ts_utc < ?1
               AND action NOT IN ('worktree.bind', 'worktree.unbind')
               AND id <= ?2
             ORDER BY id ASC LIMIT ?3",
        )
        .map_err(failed)?;
    let ids_to_delete: Vec<i64> = stmt
        .query_map(params![cutoff, effective_ceiling, PRUNE_BATCH], |row| {
            row.get(0)
        })
        .map_err(failed)?
        .collect::<Result<_, _>>()
        .map_err(failed)?;
    drop(stmt);

    if ids_to_delete.is_empty() {
        tx.commit().map_err(failed)?;
        return Ok(0);
    }

    if update_hash_anchor {
        if let Some(&last_deleted) = ids_to_delete.last() {
            if let Some(last_hash) = tx
                .query_row(
                    "SELECT row_hash FROM event_hashes WHERE event_id = ?1",
                    params![last_deleted],
                    |row| row.get::<_, String>(0),
                )
                .optional()
                .map_err(failed)?
            {
                tx.execute(
                    "INSERT INTO daemon_meta (key, value) VALUES ('chain_anchor_hash', ?1)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    params![last_hash],
                )
                .map_err(failed)?;
            }
        }
    }

    let mut deleted = 0usize;
    for id in &ids_to_delete {
        deleted += tx
            .execute("DELETE FROM events WHERE id = ?1", params![id])
            .map_err(failed)?;
        if update_hash_anchor {
            tx.execute("DELETE FROM event_hashes WHERE event_id = ?1", params![id])
                .map_err(failed)?;
        }
    }
    tx.commit().map_err(failed)?;
    Ok(deleted)
}

#[cfg(unix)]
fn current_uid() -> u32 {
    // SAFETY: `geteuid` is always safe to call and has no preconditions.
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
fn current_uid() -> u32 {
    0
}

/// Parses comma-separated numeric UIDs from a CLI or environment value.
pub fn parse_allowed_uids(raw: &str) -> Result<HashSet<u32>, String> {
    let mut set = HashSet::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let uid = trimmed
            .parse::<u32>()
            .map_err(|_| format!("invalid UID {trimmed:?}"))?;
        set.insert(uid);
    }
    Ok(set)
}

/// Unix domain socket server for `waylode-auditd`.
#[cfg(unix)]
pub struct AuditServer {
    socket_path: PathBuf,
    stop: Arc<std::sync::atomic::AtomicBool>,
    wake: Arc<crate::local_socket::Wake>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(unix)]
impl AuditServer {
    /// Starts the audit daemon socket server on `socket_path`, serving `store`
    /// to peers whose OS-verified UID is in `allowed_uids`.
    pub fn start(
        socket_path: PathBuf,
        store: Arc<AuditStore>,
        mut allowed_uids: HashSet<u32>,
        socket_mode: u32,
    ) -> Result<Self, String> {
        if allowed_uids.is_empty() {
            // Default to same-UID local mode when no explicit allowlist is supplied.
            allowed_uids.insert(current_uid());
        }
        let dir_mode = if socket_mode & 0o077 != 0 {
            0o750
        } else {
            0o700
        };
        let listener = crate::local_socket::bind_service_socket(
            &socket_path,
            dir_mode,
            socket_mode,
            "audit daemon socket",
        )?;
        let wake = Arc::new(
            crate::local_socket::Wake::new().map_err(|e| format!("create wake pipe: {e}"))?,
        );
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_thread = Arc::clone(&stop);
        let wake_thread = Arc::clone(&wake);
        let allowed = Arc::new(allowed_uids);

        let handle = std::thread::Builder::new()
            .name("waylode-auditd-accept".into())
            .spawn(move || {
                use std::os::unix::io::AsRawFd;
                while !stop_thread.load(std::sync::atomic::Ordering::Acquire) {
                    let ready = crate::local_socket::wait_readable_or_woken(
                        listener.as_raw_fd(),
                        wake_thread.reader_fd(),
                    );
                    if stop_thread.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    if ready.woken {
                        wake_thread.drain();
                    }
                    if !ready.listener {
                        continue;
                    }
                    loop {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                let store = Arc::clone(&store);
                                let allowed = Arc::clone(&allowed);
                                handle_client_connection(stream, &store, &allowed);
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(e) => {
                                log::warn!(target: "auditd", "accept failed: {e}");
                                break;
                            }
                        }
                    }
                }
            })
            .map_err(|e| format!("spawn auditd accept thread: {e}"))?;

        Ok(Self {
            socket_path,
            stop,
            wake,
            handle: Some(handle),
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Signals the accept loop to stop and joins the server thread.
    pub fn shutdown(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        self.wake.notify();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

#[cfg(unix)]
impl Drop for AuditServer {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

#[cfg(unix)]
fn handle_client_connection(
    mut stream: std::os::unix::net::UnixStream,
    store: &AuditStore,
    allowed_uids: &HashSet<u32>,
) {
    use std::io::{BufRead, BufReader, Read, Write};
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

    let Some(creds) = crate::local_socket::peer_credentials(&stream) else {
        let _ = write_response(
            &mut stream,
            &Response::Error {
                code: "peer_cred_unavailable".into(),
                message: "Could not verify OS peer credentials.".into(),
            },
        );
        return;
    };
    if !allowed_uids.contains(&creds.uid) {
        let _ = write_response(
            &mut stream,
            &Response::Error {
                code: "permission_denied".into(),
                message: format!(
                    "Peer UID {} is not authorized to access the audit daemon.",
                    creds.uid
                ),
            },
        );
        return;
    }

    let mut line = String::new();
    let reader_stream = match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    };
    let mut reader = BufReader::new(reader_stream.take((MAX_FRAME_BYTES + 1) as u64));
    match reader.read_line(&mut line) {
        Ok(0) => return,
        Ok(n) if n > MAX_FRAME_BYTES => {
            let _ = write_response(
                &mut stream,
                &Response::Error {
                    code: "frame_too_large".into(),
                    message: format!("RPC frame exceeds {MAX_FRAME_BYTES} byte limit."),
                },
            );
            return;
        }
        Ok(_) => {}
        Err(e) => {
            let _ = write_response(
                &mut stream,
                &Response::Error {
                    code: "read_failed".into(),
                    message: format!("Failed reading RPC request: {e}"),
                },
            );
            return;
        }
    }

    let response = match serde_json::from_str::<Request>(line.trim_end()) {
        Ok(req) => store.handle_request(req),
        Err(e) => Response::Error {
            code: "invalid_request".into(),
            message: format!("Rejected invalid or disallowed audit RPC request: {e}"),
        },
    };
    let _ = write_response(&mut stream, &response);
    let _ = stream.flush();
}

#[cfg(unix)]
fn write_response(
    stream: &mut std::os::unix::net::UnixStream,
    response: &Response,
) -> std::io::Result<()> {
    use std::io::Write;
    let mut bytes = serde_json::to_vec(response)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    bytes.push(b'\n');
    stream.write_all(&bytes)
}

/// Client for communicating with `waylode-auditd` over its local Unix socket.
#[derive(Debug, Clone)]
pub struct AuditClient {
    socket_path: PathBuf,
}

impl AuditClient {
    pub fn new(socket_path: PathBuf) -> Self {
        Self { socket_path }
    }

    pub fn from_env() -> Option<Self> {
        configured_socket_path().map(Self::new)
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    #[cfg(unix)]
    pub fn call(&self, request: &Request) -> Result<Response, LedgerError> {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::os::unix::net::UnixStream;

        let mut stream = UnixStream::connect(&self.socket_path).map_err(|e| {
            LedgerError::new(
                "audit_daemon_unreachable",
                format!(
                    "cannot connect to audit daemon at {}: {e}",
                    self.socket_path.display()
                ),
            )
        })?;
        let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IO_TIMEOUT));

        let mut payload = serde_json::to_vec(request)
            .map_err(|e| LedgerError::new("encode_failed", e.to_string()))?;
        if payload.len() >= MAX_FRAME_BYTES {
            return Err(LedgerError::new(
                "frame_too_large",
                format!("request exceeds {MAX_FRAME_BYTES} byte limit"),
            ));
        }
        payload.push(b'\n');
        stream.write_all(&payload).map_err(|e| {
            LedgerError::new("audit_daemon_unreachable", format!("write request: {e}"))
        })?;
        stream.flush().map_err(|e| {
            LedgerError::new("audit_daemon_unreachable", format!("flush request: {e}"))
        })?;

        let mut line = String::new();
        let mut reader = BufReader::new(stream.take((MAX_FRAME_BYTES + 1) as u64));
        let n = reader.read_line(&mut line).map_err(|e| {
            LedgerError::new("audit_daemon_unreachable", format!("read response: {e}"))
        })?;
        if n == 0 {
            return Err(LedgerError::new(
                "audit_daemon_unreachable",
                "audit daemon closed connection without answering",
            ));
        }
        if n > MAX_FRAME_BYTES {
            return Err(LedgerError::new(
                "frame_too_large",
                "audit daemon response exceeded frame limit",
            ));
        }
        serde_json::from_str::<Response>(line.trim_end())
            .map_err(|e| LedgerError::new("decode_failed", format!("invalid daemon response: {e}")))
    }

    #[cfg(not(unix))]
    pub fn call(&self, _request: &Request) -> Result<Response, LedgerError> {
        Err(LedgerError::new(
            "unsupported_platform",
            "privilege-separated Unix socket audit daemon is only supported on Unix",
        ))
    }

    pub fn ping(&self) -> Result<(u32, u32), LedgerError> {
        match self.call(&Request::Ping {})? {
            Response::Pong {
                daemon_pid,
                daemon_uid,
            } => Ok((daemon_pid, daemon_uid)),
            Response::Error { code, message } => Err(error_from_rpc(&code, message)),
            other => Err(LedgerError::new(
                "unexpected_response",
                format!("expected pong, got {other:?}"),
            )),
        }
    }

    pub fn append(&self, draft: Draft, ordinal: i64) -> Result<i64, LedgerError> {
        match self.call(&Request::Append { draft, ordinal })? {
            Response::Appended { id, .. } => Ok(id),
            Response::Error { code, message } => Err(error_from_rpc(&code, message)),
            other => Err(LedgerError::new(
                "unexpected_response",
                format!("expected appended, got {other:?}"),
            )),
        }
    }

    pub fn query(
        &self,
        repo_path: &str,
        query: &EventQuery,
        max_bytes: Option<usize>,
    ) -> Result<Option<EventPage>, LedgerError> {
        match self.call(&Request::Query {
            repo_path: repo_path.to_string(),
            query: query.clone(),
            max_bytes,
        })? {
            Response::QueryPage { page } => Ok(page),
            Response::Error { code, message } => Err(error_from_rpc(&code, message)),
            other => Err(LedgerError::new(
                "unexpected_response",
                format!("expected query_page, got {other:?}"),
            )),
        }
    }

    pub fn tail(
        &self,
        repo_path: &str,
        cursor: i64,
        limit: u32,
        newest: bool,
        max_bytes: Option<usize>,
    ) -> Result<Option<(Vec<LedgerEvent>, bool)>, LedgerError> {
        match self.call(&Request::Tail {
            repo_path: repo_path.to_string(),
            cursor,
            limit,
            newest,
            max_bytes,
        })? {
            Response::TailPage { events, truncated } => Ok(events.map(|ev| (ev, truncated))),
            Response::Error { code, message } => Err(error_from_rpc(&code, message)),
            other => Err(LedgerError::new(
                "unexpected_response",
                format!("expected tail_page, got {other:?}"),
            )),
        }
    }

    pub fn latest_cursor(&self, repo_path: &str) -> Result<i64, LedgerError> {
        match self.call(&Request::LatestCursor {
            repo_path: repo_path.to_string(),
        })? {
            Response::Cursor { id } => Ok(id),
            Response::Error { code, message } => Err(error_from_rpc(&code, message)),
            other => Err(LedgerError::new(
                "unexpected_response",
                format!("expected cursor, got {other:?}"),
            )),
        }
    }

    pub fn status(&self, repo_path: &str, readonly: bool) -> LedgerStatus {
        match self.call(&Request::Status {
            repo_path: repo_path.to_string(),
            readonly,
        }) {
            Ok(Response::Status { status }) => *status,
            Ok(Response::Error { message, .. }) => degraded_status(&self.socket_path, message),
            Ok(other) => degraded_status(
                &self.socket_path,
                format!("unexpected status response from audit daemon: {other:?}"),
            ),
            Err(e) => degraded_status(&self.socket_path, e.message),
        }
    }

    pub fn get_export_cursor(
        &self,
        repo_path: &str,
        space_id: &str,
    ) -> Result<Option<ExportCursor>, LedgerError> {
        match self.call(&Request::GetExportCursor {
            repo_path: repo_path.to_string(),
            space_id: space_id.to_string(),
        })? {
            Response::ExportCursor { cursor } => Ok(cursor),
            Response::Error { code, message } => Err(error_from_rpc(&code, message)),
            other => Err(LedgerError::new(
                "unexpected_response",
                format!("expected export_cursor, got {other:?}"),
            )),
        }
    }

    pub fn advance_export_cursor(
        &self,
        repo_path: &str,
        cursor: ExportCursor,
    ) -> Result<ExportCursor, LedgerError> {
        match self.call(&Request::AdvanceExportCursor {
            repo_path: repo_path.to_string(),
            cursor,
        })? {
            Response::ExportCursor {
                cursor: Some(saved),
            } => Ok(saved),
            Response::Error { code, message } => Err(error_from_rpc(&code, message)),
            other => Err(LedgerError::new(
                "unexpected_response",
                format!("expected export_cursor, got {other:?}"),
            )),
        }
    }

    pub fn list_export_cursors(&self, repo_path: &str) -> Result<Vec<ExportCursor>, LedgerError> {
        match self.call(&Request::ListExportCursors {
            repo_path: repo_path.to_string(),
        })? {
            Response::ExportCursors { cursors } => Ok(cursors),
            Response::Error { code, message } => Err(error_from_rpc(&code, message)),
            other => Err(LedgerError::new(
                "unexpected_response",
                format!("expected export_cursors, got {other:?}"),
            )),
        }
    }

    pub fn prune_events(
        &self,
        repo_path: &str,
        older_than_days: u32,
        keep_newest: i64,
    ) -> Result<usize, LedgerError> {
        match self.call(&Request::Prune {
            repo_path: repo_path.to_string(),
            older_than_days,
            keep_newest,
        })? {
            Response::Pruned { deleted } => Ok(deleted),
            Response::Error { code, message } => Err(error_from_rpc(&code, message)),
            other => Err(LedgerError::new(
                "unexpected_response",
                format!("expected pruned, got {other:?}"),
            )),
        }
    }

    pub fn import_legacy(
        &self,
        repo_path: &str,
        legacy_db_path: Option<String>,
    ) -> Result<LegacyImportReport, LedgerError> {
        match self.call(&Request::ImportLegacy {
            repo_path: repo_path.to_string(),
            legacy_db_path,
        })? {
            Response::Imported { report } => Ok(report),
            Response::Error { code, message } => Err(error_from_rpc(&code, message)),
            other => Err(LedgerError::new(
                "unexpected_response",
                format!("expected imported, got {other:?}"),
            )),
        }
    }

    pub fn verify_chain(&self, repo_path: &str) -> Result<ChainVerifyReport, LedgerError> {
        match self.call(&Request::VerifyChain {
            repo_path: repo_path.to_string(),
        })? {
            Response::ChainVerified { report } => Ok(report),
            Response::Error { code, message } => Err(error_from_rpc(&code, message)),
            other => Err(LedgerError::new(
                "unexpected_response",
                format!("expected chain_verified, got {other:?}"),
            )),
        }
    }
}

fn error_from_rpc(code: &str, message: String) -> LedgerError {
    let static_code: &'static str = match code {
        "duplicate_reflog" => "duplicate_reflog",
        "not_initialised" => "not_initialised",
        "permission_denied" => "permission_denied",
        "invalid_request" => "invalid_request",
        "audit_daemon_unreachable" => "audit_daemon_unreachable",
        "cursor_regression" => "cursor_regression",
        "legacy_not_found" => "legacy_not_found",
        _ => "audit_daemon_error",
    };
    LedgerError::new(static_code, message)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::ledger::{self, ActorKind, Outcome};
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixStream;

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
    fn daemon_enforces_0700_dir_and_0600_sqlite_files_and_appends_over_socket() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = tmp.path().join("storage");
        let sock = tmp.path().join("sock").join("audit.sock");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let repo_str = repo.to_string_lossy().to_string();

        let store = Arc::new(AuditStore::open(storage.clone()).unwrap());
        let server =
            AuditServer::start(sock.clone(), Arc::clone(&store), HashSet::new(), 0o600).unwrap();

        let dir_mode = std::fs::metadata(&storage).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "storage directory must be 0700");

        let client = AuditClient::new(sock.clone());
        let (pid, uid) = client.ping().unwrap();
        assert_eq!(pid, std::process::id());
        assert_eq!(uid, current_uid());

        // Secret redaction inside the daemon prior to persistence.
        let fake_token = format!("{}_{}", "ghp", "123456789012345678901234567890123456");
        let secret_draft = sample_draft(&repo_str, "mcp.tool_call", &fake_token);
        let id = client.append(secret_draft, 0).unwrap();
        assert_eq!(id, 1);

        let db_path = store.db_path_for_repo(&repo_str);
        let db_mode = std::fs::metadata(&db_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(db_mode, 0o600, "SQLite ledger file must be 0600");

        let page = client
            .query(&repo_str, &EventQuery::default(), None)
            .unwrap()
            .unwrap();
        assert_eq!(page.events.len(), 1);
        assert!(
            !page.events[0]
                .object
                .as_deref()
                .unwrap_or("")
                .contains(&fake_token[..14]),
            "secret must be redacted before persistence"
        );

        let chain = client.verify_chain(&repo_str).unwrap();
        assert!(chain.verified);
        assert_eq!(chain.checked_rows, 1);

        server.shutdown();
    }

    #[test]
    fn daemon_rejects_arbitrary_sql_and_delete_requests() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(AuditStore::open(tmp.path().join("storage")).unwrap());
        let sock = tmp.path().join("audit.sock");
        let server =
            AuditServer::start(sock.clone(), Arc::clone(&store), HashSet::new(), 0o600).unwrap();

        for raw in [
            r#"{"op":"sql","query":"DELETE FROM events"}"#,
            r#"{"op":"delete","id":1}"#,
            r#"{"op":"ping","extra_sql":"DROP TABLE events"}"#,
        ] {
            let mut stream = UnixStream::connect(&sock).unwrap();
            stream.write_all(format!("{raw}\n").as_bytes()).unwrap();
            let mut line = String::new();
            BufReader::new(stream).read_line(&mut line).unwrap();
            let resp: Response = serde_json::from_str(line.trim_end()).unwrap();
            match resp {
                Response::Error { code, .. } => assert_eq!(code, "invalid_request"),
                other => panic!("expected invalid_request error, got {other:?}"),
            }
        }

        server.shutdown();
    }

    #[test]
    fn stopping_daemon_marks_status_degraded_and_enforces_fail_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(AuditStore::open(tmp.path().join("storage")).unwrap());
        let sock = tmp.path().join("audit.sock");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let repo_str = repo.to_string_lossy().to_string();

        let server =
            AuditServer::start(sock.clone(), Arc::clone(&store), HashSet::new(), 0o600).unwrap();
        let client = AuditClient::new(sock.clone());
        let live_status = client.status(&repo_str, false);
        assert!(live_status.recording);
        assert!(!live_status.degraded);

        server.shutdown();

        let dead_status = client.status(&repo_str, false);
        assert!(!dead_status.recording);
        assert!(dead_status.degraded);
        assert_eq!(dead_status.recording_state, STATE_DEGRADED);
        assert_eq!(dead_status.error_code, "audit_daemon_unreachable");

        let serial = crate::test_support::env_serial();
        let _env = crate::test_support::bind_env(&serial)
            .set(AUDIT_SOCKET_ENV, &sock)
            .set(AUDIT_FAIL_CLOSED_ENV, "1");
        let gate = check_fail_closed_gate();
        assert!(
            gate.is_err(),
            "fail-closed gate must refuse when daemon is down"
        );

        let status_via_ledger = ledger::status(&repo_str);
        assert!(status_via_ledger.degraded);
        assert_eq!(status_via_ledger.recording_state, STATE_DEGRADED);
    }

    #[test]
    fn prune_never_deletes_rows_newer_than_any_confirmed_export_cursor() {
        let tmp = tempfile::tempdir().unwrap();
        let store = AuditStore::open(tmp.path().join("storage")).unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let repo_str = repo.to_string_lossy().to_string();

        for i in 1..=6 {
            store
                .append(&sample_draft(&repo_str, "git.commit", &format!("c{i}")), 0)
                .unwrap();
        }
        // Wait briefly so all 6 rows have ts_utc strictly before now_millis() for older_than_days = 0.
        std::thread::sleep(Duration::from_millis(5));

        // Space A confirmed up to event 4; Space B confirmed only up to event 2.
        store
            .advance_export_cursor(
                &repo_str,
                &ExportCursor {
                    space_id: "space-a".into(),
                    last_event_id: 4,
                    last_ulid: None,
                    last_ts_utc: None,
                    head_seq: 4,
                    head_sha256: GENESIS_HASH.into(),
                    updated_at: String::new(),
                },
            )
            .unwrap();
        store
            .advance_export_cursor(
                &repo_str,
                &ExportCursor {
                    space_id: "space-b".into(),
                    last_event_id: 2,
                    last_ulid: None,
                    last_ts_utc: None,
                    head_seq: 2,
                    head_sha256: GENESIS_HASH.into(),
                    updated_at: String::new(),
                },
            )
            .unwrap();

        // Keep newest 1, older than 0 days -> without export cursors, ids 1..=5 would be deleted.
        // With export cursors, MIN(4, 2) = 2, so only ids 1..=2 may be deleted!
        let deleted = store.prune_events(&repo_str, 0, 1).unwrap();
        assert_eq!(
            deleted, 2,
            "must not delete rows newer than space-b cursor (id 2)"
        );

        let remaining = store
            .query(&repo_str, &EventQuery::default(), None)
            .unwrap()
            .unwrap()
            .events;
        let ids: Vec<i64> = remaining.iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![3, 4, 5, 6]);

        // Hash chain must still verify cleanly after anchored pruning!
        let verify = store.verify_hash_chain(&repo_str).unwrap();
        assert!(
            verify.verified,
            "chain should verify after pruning: {:?}",
            verify.error
        );
        assert_eq!(verify.checked_rows, 4);
    }

    #[test]
    fn legacy_import_migrates_rows_and_verifies_sha256_hash_chain() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let repo_str = repo.to_string_lossy().to_string();

        // Write 3 legacy events directly to <repo>/.devcouncil/ledger.sqlite.
        for i in 1..=3 {
            ledger::append(sample_draft(
                &repo_str,
                "git.commit",
                &format!("legacy-{i}"),
            ))
            .unwrap();
        }
        assert!(ledger::ledger_path(&repo_str).exists());

        let store = AuditStore::open(tmp.path().join("storage")).unwrap();
        let first = store.import_legacy_ledger(&repo_str, None).unwrap();
        assert_eq!(first.imported, 3);
        assert_eq!(first.skipped, 0);
        assert!(first.chain_verified);

        // Idempotent second import skips all 3 rows.
        let second = store.import_legacy_ledger(&repo_str, None).unwrap();
        assert_eq!(second.imported, 0);
        assert_eq!(second.skipped, 3);
        assert!(second.chain_verified);

        // Tampering with a stored row breaks verify_hash_chain.
        let db = store.db_path_for_repo(&repo_str);
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute("UPDATE events SET object = 'tampered' WHERE id = 2", [])
                .unwrap();
        }
        let tampered = store.verify_hash_chain(&repo_str).unwrap();
        assert!(!tampered.verified);
        assert!(tampered.error.unwrap_or_default().contains("hash mismatch"));
    }
}
