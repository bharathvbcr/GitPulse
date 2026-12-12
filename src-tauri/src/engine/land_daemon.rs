//! Repo-scoped local merge-train coordinator daemon over IPC with durable WAL journal.
//!
//! Unifies desktop (`waylode`), MCP (`waylode-mcp`), and CLI (`waylode-worktree`)
//! landing traffic through a single per-repository coordinator process listening
//! on `<common>/gitpulse/land.sock` (Unix) or `\\.\pipe\waylode-land-<hash16>` (Windows).
//!
//! # Durability & Security Invariants
//!
//! - **Write-ahead journal**: Every accepted `LandRequest` batch and proposal-land
//!   request is durably persisted in `<common>/gitpulse/land_journal.sqlite` (SQLite
//!   WAL) before the daemon acknowledges acceptance. On restart after a crash or
//!   forced kill, incomplete entries are reconciled against `land_identities`
//!   (avoiding duplicate merges) and unfinished entries are replayed.
//! - **Socket permissions**: Startup rejects symlinked, wrong-owner, or
//!   group/world-accessible (`mode & 0o077 != 0`) socket directories. The Unix
//!   socket is bound with `0o600` permissions.
//! - **Trust & policy**: Every mutating RPC verifies repository trust
//!   (`repository_trust::require`) and runs `harness::guard_command` before
//!   modifying any Git ref.
//! - **Protocol handshake**: Clients and daemon exchange `PROTOCOL_VERSION` on
//!   connect; mismatched desktop/MCP/CLI binaries fail fast with a clear restart
//!   message.
//! - **Warm worker pool & idle shutdown**: One `LandQueueRegistry` stays warm
//!   across short-lived CLI invocations (preserving lane workers and AIMD
//!   `key_states`), and the daemon exits cleanly after an idle timeout.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::engine::git_cli::{git_text, resolve_git_common_dir, validate_repo};
use crate::engine::land_proposals::{
    drop_proposal_by_ref, land_proposal, LandProposalOutcome, LandProposalRequest,
};
use crate::engine::land_queue::{
    LandError, LandOutcome, LandQueueConfig, LandQueueRegistry, LandRequest, LandTelemetry,
};
use crate::engine::sqlite_wal::{enter_wal, LEDGER_WAL_PATIENCE};
use crate::ipc_error::CommandError;
use crate::ledger::land_identity::check_already_landed;

/// IPC wire protocol version enforced during the initial Hello handshake.
pub const PROTOCOL_VERSION: u32 = 1;

/// Default idle timeout before a headless coordinator daemon exits cleanly.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(60);

/// Minimum and maximum allowed `--idle-exit-ms` values.
pub const MIN_IDLE_EXIT: Duration = Duration::from_millis(200);
pub const MAX_IDLE_EXIT: Duration = Duration::from_secs(60 * 60);

/// Hard cap on a single NDJSON IPC frame (16 MiB).
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// Maximum time an IPC client waits for an auto-spawned daemon to start listening.
const START_DEADLINE: Duration = Duration::from_secs(5);

/// Optional environment override for the coordinator daemon binary path.
pub const DAEMON_BIN_ENV: &str = "WAYLODE_LAND_DAEMON_BIN";

/// Optional environment override for idle timeout (milliseconds) when auto-spawning.
pub const DAEMON_IDLE_MS_ENV: &str = "WAYLODE_LAND_DAEMON_IDLE_MS";

static ENTRY_SEQ: AtomicU64 = AtomicU64::new(1);

// ── Wire Protocol ────────────────────────────────────────────────────────────

/// Serializable representation of [`LandRequest`] sent over IPC and persisted
/// in the write-ahead journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireLandRequest {
    pub repo: PathBuf,
    pub branch: String,
    pub target_branch: String,
    pub source_oid: String,
    pub squash: bool,
    pub commit_message: Option<String>,
    pub allow_solo_hook_fallback: bool,
    pub hot_files: Vec<String>,
    pub branch_wide_ticket: bool,
    pub verify_in_scratch: bool,
}

impl From<&LandRequest> for WireLandRequest {
    fn from(req: &LandRequest) -> Self {
        Self {
            repo: req.repo.clone(),
            branch: req.branch.clone(),
            target_branch: req.target_branch.clone(),
            source_oid: req.source_oid.clone(),
            squash: req.squash,
            commit_message: req.commit_message.clone(),
            allow_solo_hook_fallback: req.allow_solo_hook_fallback,
            hot_files: req.hot_files.clone(),
            branch_wide_ticket: req.branch_wide_ticket,
            verify_in_scratch: req.verify_in_scratch,
        }
    }
}

impl From<WireLandRequest> for LandRequest {
    fn from(wire: WireLandRequest) -> Self {
        Self {
            repo: wire.repo,
            branch: wire.branch,
            target_branch: wire.target_branch,
            source_oid: wire.source_oid,
            squash: wire.squash,
            commit_message: wire.commit_message,
            allow_solo_hook_fallback: wire.allow_solo_hook_fallback,
            hot_files: wire.hot_files,
            branch_wide_ticket: wire.branch_wide_ticket,
            verify_in_scratch: wire.verify_in_scratch,
            cancel: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientFrame {
    Hello {
        protocol_version: u32,
        client_kind: String,
        repo_path: String,
    },
    SubmitBatch {
        repo_path: String,
        requests: Vec<WireLandRequest>,
    },
    LandProposal {
        repo_path: String,
        request: LandProposalRequest,
    },
    Ping,
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerFrame {
    HelloAck {
        protocol_version: u32,
        daemon_pid: u32,
        ok: bool,
        error: Option<String>,
    },
    BatchAccepted {
        batch_id: String,
        entry_ids: Vec<String>,
    },
    BatchResult {
        batch_id: String,
        outcomes: Vec<Result<LandOutcome, LandError>>,
    },
    ProposalAccepted {
        entry_id: String,
    },
    ProposalResult {
        entry_id: String,
        outcome: Result<LandProposalOutcome, String>,
    },
    Pong {
        daemon_pid: u32,
        protocol_version: u32,
        active_lanes: usize,
        warm_key_states: usize,
        idle_ms: u64,
    },
    Error {
        message: String,
    },
    ShutdownAck,
}

fn write_json_frame<W: Write, T: Serialize>(writer: &mut W, value: &T) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "IPC frame size {} exceeds maximum {} bytes",
                bytes.len(),
                MAX_FRAME_BYTES
            ),
        ));
    }
    bytes.push(b'\n');
    writer.write_all(&bytes)?;
    writer.flush()
}

fn read_json_frame<R: BufRead, T: for<'de> Deserialize<'de>>(
    reader: &mut R,
) -> std::io::Result<Option<T>> {
    let mut buf = Vec::new();
    let mut limited = reader.take((MAX_FRAME_BYTES + 1) as u64);
    let n = limited.read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    if buf.len() > MAX_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("IPC frame exceeds maximum {MAX_FRAME_BYTES} bytes"),
        ));
    }
    let trimmed = buf
        .strip_suffix(b"\n")
        .unwrap_or(&buf)
        .strip_suffix(b"\r")
        .unwrap_or_else(|| buf.strip_suffix(b"\n").unwrap_or(&buf));
    if trimmed.is_empty() {
        return Ok(None);
    }
    let parsed = serde_json::from_slice(trimmed)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    Ok(Some(parsed))
}

fn protocol_mismatch_message(client_version: u32, server_version: u32) -> String {
    format!(
        "Merge-train coordinator protocol version mismatch (client v{client_version}, daemon v{server_version}). \
         Restart the local merge-train coordinator daemon and ensure desktop, MCP, and CLI binaries are on the same version."
    )
}

// ── Paths & Socket Directory Security ────────────────────────────────────────

/// Returns the repo-scoped coordinator state directory `<common>/gitpulse/land-ipc/`.
pub fn daemon_dir(repo: &Path) -> Result<PathBuf, CommandError> {
    Ok(resolve_git_common_dir(repo)?
        .join("gitpulse")
        .join("land-ipc"))
}

/// Returns the repo-scoped Unix domain socket path `<common>/gitpulse/land-ipc/land.sock`.
pub fn socket_path(repo: &Path) -> Result<PathBuf, CommandError> {
    Ok(daemon_dir(repo)?.join("land.sock"))
}

/// Returns the repo-scoped Windows named pipe path derived from `<common>/gitpulse/`.
pub fn pipe_name(repo: &Path) -> Result<String, CommandError> {
    let common = resolve_git_common_dir(repo)?;
    let canon = std::fs::canonicalize(&common).unwrap_or(common);
    let digest = Sha256::digest(canon.to_string_lossy().as_bytes());
    let mut hex = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Ok(format!(r"\\.\pipe\waylode-land-{hex}"))
}

/// Validates (and creates if missing) `<common>/gitpulse/` as a private,
/// non-symlinked directory owned by the current user with `0o700` permissions.
///
/// Rejects:
/// - Symlinked socket directories (and symlinked socket files inside it).
/// - Non-directory entries.
/// - On Unix: directories owned by another UID or with any group/world permission
///   bits set (`mode & 0o077 != 0`, including world-readable `0o755`).
pub fn validate_socket_dir(dir: &Path) -> Result<(), CommandError> {
    if let Some(parent) = dir.parent() {
        match std::fs::symlink_metadata(parent) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err(CommandError::plain(format!(
                        "Refusing symlinked IPC parent directory: {}",
                        parent.display()
                    )));
                }
                if !meta.file_type().is_dir() {
                    return Err(CommandError::plain(format!(
                        "IPC parent path is not a directory: {}",
                        parent.display()
                    )));
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                std::fs::create_dir_all(parent).map_err(|e| {
                    CommandError::plain(format!(
                        "Failed to create IPC parent directory {}: {e}",
                        parent.display()
                    ))
                })?;
            }
            Err(err) => {
                return Err(CommandError::plain(format!(
                    "Failed to inspect IPC parent directory {}: {err}",
                    parent.display()
                )));
            }
        }
    }
    match std::fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(CommandError::plain(format!(
                    "Refusing symlinked IPC socket directory: {}",
                    dir.display()
                )));
            }
            if !meta.file_type().is_dir() {
                return Err(CommandError::plain(format!(
                    "IPC socket directory path is not a directory: {}",
                    dir.display()
                )));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::{MetadataExt, PermissionsExt};
                let mode = meta.permissions().mode() & 0o777;
                if mode & 0o077 != 0 {
                    return Err(CommandError::plain(format!(
                        "Refusing world-readable or group-accessible IPC socket directory {} (mode 0o{:03o}; expected 0o700)",
                        dir.display(),
                        mode
                    )));
                }
                // SAFETY: geteuid() is always safe to call.
                let euid = unsafe { libc::geteuid() };
                if meta.uid() != euid {
                    return Err(CommandError::plain(format!(
                        "Refusing IPC socket directory {} owned by uid {} (expected uid {})",
                        dir.display(),
                        meta.uid(),
                        euid
                    )));
                }
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            // Ensure parent exists and is not a symlinked leaf trap.
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                let mut builder = std::fs::DirBuilder::new();
                builder.mode(0o700);
                builder.create(dir).map_err(|e| {
                    CommandError::plain(format!(
                        "Failed to create private IPC socket directory {}: {e}",
                        dir.display()
                    ))
                })?;
                // Re-check permissions in case umask or race interfered.
                let meta = std::fs::symlink_metadata(dir).map_err(|e| {
                    CommandError::plain(format!(
                        "Failed to stat IPC socket directory {}: {e}",
                        dir.display()
                    ))
                })?;
                if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                    return Err(CommandError::plain(format!(
                        "IPC socket directory {} changed unexpectedly during creation",
                        dir.display()
                    )));
                }
                use std::os::unix::fs::PermissionsExt;
                let mode = meta.permissions().mode() & 0o777;
                if mode & 0o077 != 0 {
                    return Err(CommandError::plain(format!(
                        "IPC socket directory {} created with insecure mode 0o{:03o}",
                        dir.display(),
                        mode
                    )));
                }
            }
            #[cfg(not(unix))]
            {
                std::fs::create_dir_all(dir).map_err(|e| {
                    CommandError::plain(format!(
                        "Failed to create IPC socket directory {}: {e}",
                        dir.display()
                    ))
                })?;
            }
        }
        Err(err) => {
            return Err(CommandError::plain(format!(
                "Failed to inspect IPC socket directory {}: {err}",
                dir.display()
            )));
        }
    }

    // Reject a pre-existing symlink at the socket file path itself.
    let sock = dir.join("land.sock");
    if let Ok(meta) = std::fs::symlink_metadata(&sock) {
        if meta.file_type().is_symlink() {
            return Err(CommandError::plain(format!(
                "Refusing symlinked IPC socket path: {}",
                sock.display()
            )));
        }
    }

    Ok(())
}

// ── Durable Write-Ahead Journal ──────────────────────────────────────────────

/// One persisted journal record in `<common>/gitpulse/land_journal.sqlite`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub entry_id: String,
    pub batch_id: String,
    pub kind: String,
    pub repo_path: String,
    pub target_branch: String,
    pub source_oid: String,
    pub payload_json: String,
    pub status: String,
    pub result_json: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Summary of startup journal crash-recovery replay.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReplayReport {
    pub inspected: usize,
    pub reconciled_completed: usize,
    pub replayed_completed: usize,
    pub replayed_failed: usize,
}

/// SQLite WAL write-ahead journal for accepted land batches and proposal lands.
pub struct LandJournal {
    db_path: PathBuf,
}

impl LandJournal {
    /// Opens (and initializes if missing) `<dir>/land_journal.sqlite` in WAL mode.
    pub fn open(dir: &Path) -> Result<Self, CommandError> {
        let db_path = dir.join("land_journal.sqlite");
        let conn = Self::open_conn(&db_path)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS land_journal_entries (
                entry_id      TEXT PRIMARY KEY,
                batch_id      TEXT NOT NULL,
                kind          TEXT NOT NULL,
                repo_path     TEXT NOT NULL,
                target_branch TEXT NOT NULL,
                source_oid    TEXT NOT NULL,
                payload_json  TEXT NOT NULL,
                status        TEXT NOT NULL,
                result_json   TEXT,
                created_at_ms INTEGER NOT NULL,
                updated_at_ms INTEGER NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_land_journal_status
                ON land_journal_entries (status, created_at_ms);",
        )
        .map_err(|e| CommandError::plain(format!("init land_journal schema: {e}")))?;
        Ok(Self { db_path })
    }

    fn open_conn(db_path: &Path) -> Result<Connection, CommandError> {
        let conn = Connection::open(db_path)
            .map_err(|e| CommandError::plain(format!("open {}: {e}", db_path.display())))?;
        enter_wal(&conn, LEDGER_WAL_PATIENCE)
            .map_err(|e| CommandError::plain(format!("enter WAL on {}: {e}", db_path.display())))?;
        Ok(conn)
    }

    /// Persists all requests of a batch with `status = 'accepted'` in a single
    /// WAL transaction BEFORE the daemon acknowledges submission.
    pub fn record_batch_accepted(
        &self,
        batch_id: &str,
        repo_path: &str,
        requests: &[WireLandRequest],
    ) -> Result<Vec<String>, CommandError> {
        let now = now_unix_ms();
        let mut conn = Self::open_conn(&self.db_path)?;
        let tx = conn
            .transaction()
            .map_err(|e| CommandError::plain(format!("begin journal tx: {e}")))?;
        let mut entry_ids = Vec::with_capacity(requests.len());
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO land_journal_entries (
                        entry_id, batch_id, kind, repo_path, target_branch, source_oid,
                        payload_json, status, result_json, created_at_ms, updated_at_ms
                     ) VALUES (?1, ?2, 'land_branch', ?3, ?4, ?5, ?6, 'accepted', NULL, ?7, ?7)",
                )
                .map_err(|e| CommandError::plain(format!("prepare journal insert: {e}")))?;
            for req in requests {
                let entry_id = next_id("lj");
                let payload_json = serde_json::to_string(req)
                    .map_err(|e| CommandError::plain(format!("serialize WireLandRequest: {e}")))?;
                stmt.execute(params![
                    entry_id,
                    batch_id,
                    repo_path,
                    req.target_branch,
                    req.source_oid,
                    payload_json,
                    now
                ])
                .map_err(|e| CommandError::plain(format!("insert journal entry: {e}")))?;
                entry_ids.push(entry_id);
            }
        }
        tx.commit()
            .map_err(|e| CommandError::plain(format!("commit journal batch: {e}")))?;
        Ok(entry_ids)
    }

    /// Persists a proposal-land request with `status = 'accepted'` before ack.
    pub fn record_proposal_accepted(
        &self,
        repo_path: &str,
        request: &LandProposalRequest,
    ) -> Result<String, CommandError> {
        let now = now_unix_ms();
        let entry_id = next_id("lp");
        let batch_id = next_id("pb");
        let source_oid = request
            .proposal_ref
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .to_string();
        let payload_json = serde_json::to_string(request)
            .map_err(|e| CommandError::plain(format!("serialize LandProposalRequest: {e}")))?;
        let mut conn = Self::open_conn(&self.db_path)?;
        let tx = conn
            .transaction()
            .map_err(|e| CommandError::plain(format!("begin proposal journal tx: {e}")))?;
        tx.execute(
            "INSERT INTO land_journal_entries (
                entry_id, batch_id, kind, repo_path, target_branch, source_oid,
                payload_json, status, result_json, created_at_ms, updated_at_ms
             ) VALUES (?1, ?2, 'land_proposal', ?3, ?4, ?5, ?6, 'accepted', NULL, ?7, ?7)",
            params![
                entry_id,
                batch_id,
                repo_path,
                request.target_branch,
                source_oid,
                payload_json,
                now
            ],
        )
        .map_err(|e| CommandError::plain(format!("insert proposal journal entry: {e}")))?;
        tx.commit()
            .map_err(|e| CommandError::plain(format!("commit proposal journal tx: {e}")))?;
        Ok(entry_id)
    }

    pub fn mark_in_flight(&self, entry_id: &str) -> Result<(), CommandError> {
        self.update_status(entry_id, "in_flight", None)
    }

    pub fn mark_completed(&self, entry_id: &str, result_json: &str) -> Result<(), CommandError> {
        self.update_status(entry_id, "completed", Some(result_json))
    }

    pub fn mark_failed(&self, entry_id: &str, result_json: &str) -> Result<(), CommandError> {
        self.update_status(entry_id, "failed", Some(result_json))
    }

    fn update_status(
        &self,
        entry_id: &str,
        status: &str,
        result_json: Option<&str>,
    ) -> Result<(), CommandError> {
        let now = now_unix_ms();
        let conn = Self::open_conn(&self.db_path)?;
        conn.execute(
            "UPDATE land_journal_entries
             SET status = ?1, result_json = ?2, updated_at_ms = ?3
             WHERE entry_id = ?4",
            params![status, result_json, now, entry_id],
        )
        .map_err(|e| CommandError::plain(format!("update journal status: {e}")))?;
        Ok(())
    }

    /// Lists all entries that have not reached a terminal status (`accepted` or `in_flight`).
    pub fn list_incomplete(&self) -> Result<Vec<JournalEntry>, CommandError> {
        let conn = Self::open_conn(&self.db_path)?;
        let mut stmt = conn
            .prepare(
                "SELECT entry_id, batch_id, kind, repo_path, target_branch, source_oid,
                        payload_json, status, result_json, created_at_ms, updated_at_ms
                 FROM land_journal_entries
                 WHERE status IN ('accepted', 'in_flight')
                 ORDER BY created_at_ms ASC, rowid ASC",
            )
            .map_err(|e| CommandError::plain(format!("prepare list_incomplete: {e}")))?;
        let rows = stmt
            .query_map([], map_journal_row)
            .map_err(|e| CommandError::plain(format!("query list_incomplete: {e}")))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(|e| CommandError::plain(format!("read journal row: {e}")))?);
        }
        Ok(out)
    }

    /// Reads one entry by ID (used for recovery inspection and tests).
    pub fn get_entry(&self, entry_id: &str) -> Result<Option<JournalEntry>, CommandError> {
        let conn = Self::open_conn(&self.db_path)?;
        let mut stmt = conn
            .prepare(
                "SELECT entry_id, batch_id, kind, repo_path, target_branch, source_oid,
                        payload_json, status, result_json, created_at_ms, updated_at_ms
                 FROM land_journal_entries
                 WHERE entry_id = ?1",
            )
            .map_err(|e| CommandError::plain(format!("prepare get_entry: {e}")))?;
        let mut rows = stmt
            .query_map(params![entry_id], map_journal_row)
            .map_err(|e| CommandError::plain(format!("query get_entry: {e}")))?;
        match rows.next() {
            Some(Ok(entry)) => Ok(Some(entry)),
            Some(Err(e)) => Err(CommandError::plain(format!("read journal row: {e}"))),
            None => Ok(None),
        }
    }

    /// Replays all incomplete journaled entries on coordinator startup,
    /// reconciling already-landed ones against `land_identities`.
    pub fn replay_incomplete(
        &self,
        registry: &Arc<LandQueueRegistry>,
    ) -> Result<ReplayReport, CommandError> {
        let incomplete = self.list_incomplete()?;
        let mut report = ReplayReport {
            inspected: incomplete.len(),
            ..ReplayReport::default()
        };

        for entry in incomplete {
            match entry.kind.as_str() {
                "land_branch" => {
                    let wire: WireLandRequest = match serde_json::from_str(&entry.payload_json) {
                        Ok(w) => w,
                        Err(err) => {
                            let msg = format!("corrupt journal payload: {err}");
                            let _ = self.mark_failed(&entry.entry_id, &msg);
                            report.replayed_failed += 1;
                            continue;
                        }
                    };
                    let target_ref = format!("refs/heads/{}", wire.target_branch);
                    if let Ok(tip) = read_target_tip_opt(&wire.repo, &wire.target_branch) {
                        if let Ok(Some(matched)) =
                            check_already_landed(&wire.repo, &target_ref, &wire.source_oid, &tip)
                        {
                            let reconciled = LandOutcome {
                                branch: wire.branch.clone(),
                                target_branch: wire.target_branch.clone(),
                                source_oid: wire.source_oid.clone(),
                                landed_oid: matched.landed_oid,
                                batch_tip: tip,
                                already_landed: true,
                                reverted_by: matched.reverted_by,
                                checkout_advanced: false,
                                checkout_note: Some(
                                    "reconciled from land_identities on daemon restart".to_string(),
                                ),
                                green_ref_note: None,
                                would_refuse: None,
                                telemetry: LandTelemetry::default(),
                            };
                            let json = serde_json::to_string(&Ok::<_, LandError>(reconciled))
                                .unwrap_or_default();
                            let _ = self.mark_completed(&entry.entry_id, &json);
                            report.reconciled_completed += 1;
                            continue;
                        }
                    }

                    let _ = self.mark_in_flight(&entry.entry_id);
                    let res = registry.submit(LandRequest::from(wire));
                    let json = serde_json::to_string(&res).unwrap_or_default();
                    if res.is_ok() {
                        let _ = self.mark_completed(&entry.entry_id, &json);
                        report.replayed_completed += 1;
                    } else {
                        let _ = self.mark_failed(&entry.entry_id, &json);
                        report.replayed_failed += 1;
                    }
                }
                "land_proposal" => {
                    let req: LandProposalRequest = match serde_json::from_str(&entry.payload_json) {
                        Ok(r) => r,
                        Err(err) => {
                            let msg = format!("corrupt proposal journal payload: {err}");
                            let _ = self.mark_failed(&entry.entry_id, &msg);
                            report.replayed_failed += 1;
                            continue;
                        }
                    };
                    let repo = PathBuf::from(&entry.repo_path);
                    let target_branch = req
                        .target_branch
                        .strip_prefix("refs/heads/")
                        .unwrap_or(&req.target_branch);
                    let target_ref = format!("refs/heads/{target_branch}");
                    if !entry.source_oid.is_empty() {
                        if let Ok(tip) = read_target_tip_opt(&repo, target_branch) {
                            if let Ok(Some(matched)) =
                                check_already_landed(&repo, &target_ref, &entry.source_oid, &tip)
                            {
                                let dropped =
                                    drop_proposal_by_ref(&repo, &req.proposal_ref).unwrap_or(false);
                                let reconciled = LandProposalOutcome {
                                    proposal_ref: req.proposal_ref.clone(),
                                    target_branch: target_branch.to_string(),
                                    source_commit_oid: entry.source_oid.clone(),
                                    tree_oid: req.candidate_tree_oid.clone().unwrap_or_default(),
                                    landed_oid: matched.landed_oid,
                                    verified: true,
                                    proposal_dropped: dropped,
                                    checkout_advanced: false,
                                    checkout_note: Some(
                                        "reconciled from land_identities on daemon restart"
                                            .to_string(),
                                    ),
                                    green_ref_note: None,
                                };
                                let json = serde_json::to_string(&Ok::<_, String>(reconciled))
                                    .unwrap_or_default();
                                let _ = self.mark_completed(&entry.entry_id, &json);
                                report.reconciled_completed += 1;
                                continue;
                            }
                        }
                    }

                    let _ = self.mark_in_flight(&entry.entry_id);
                    match land_proposal(&repo, &req) {
                        Ok(outcome) => {
                            let json = serde_json::to_string(&Ok::<_, String>(outcome))
                                .unwrap_or_default();
                            let _ = self.mark_completed(&entry.entry_id, &json);
                            report.replayed_completed += 1;
                        }
                        Err(err) => {
                            let json = serde_json::to_string(&Err::<LandProposalOutcome, String>(
                                err.into_message(),
                            ))
                            .unwrap_or_default();
                            let _ = self.mark_failed(&entry.entry_id, &json);
                            report.replayed_failed += 1;
                        }
                    }
                }
                other => {
                    let _ = self.mark_failed(
                        &entry.entry_id,
                        &format!("unknown journal entry kind {other:?}"),
                    );
                    report.replayed_failed += 1;
                }
            }
        }

        Ok(report)
    }
}

fn map_journal_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<JournalEntry> {
    Ok(JournalEntry {
        entry_id: row.get(0)?,
        batch_id: row.get(1)?,
        kind: row.get(2)?,
        repo_path: row.get(3)?,
        target_branch: row.get(4)?,
        source_oid: row.get(5)?,
        payload_json: row.get(6)?,
        status: row.get(7)?,
        result_json: row.get(8)?,
        created_at_ms: row.get(9)?,
        updated_at_ms: row.get(10)?,
    })
}

fn read_target_tip_opt(repo: &Path, target_branch: &str) -> Result<String, CommandError> {
    let spec = format!("refs/heads/{target_branch}^{{commit}}");
    Ok(git_text(repo, &["rev-parse", "--verify", &spec])?
        .trim()
        .to_string())
}

fn next_id(prefix: &str) -> String {
    format!(
        "{prefix}-{}-{}-{}",
        std::process::id(),
        now_unix_ms(),
        ENTRY_SEQ.fetch_add(1, Ordering::Relaxed)
    )
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_millis() as i64
}

// ── Exclusive Daemon Lock ────────────────────────────────────────────────────

struct DaemonLock {
    _file: File,
}

impl DaemonLock {
    fn try_acquire(dir: &Path) -> Result<Option<Self>, CommandError> {
        let lock_path = dir.join("land-daemon.lock");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|e| {
                CommandError::plain(format!("open daemon lock {}: {e}", lock_path.display()))
            })?;

        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            // SAFETY: valid file descriptor.
            let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                if err.kind() == std::io::ErrorKind::WouldBlock
                    || err.raw_os_error() == Some(libc::EWOULDBLOCK)
                    || err.raw_os_error() == Some(libc::EAGAIN)
                {
                    return Ok(None);
                }
                return Err(CommandError::plain(format!(
                    "flock daemon lock {}: {err}",
                    lock_path.display()
                )));
            }
        }

        let mut f = file;
        let _ = f.set_len(0);
        let _ = writeln!(f, "{}", std::process::id());
        let _ = f.flush();
        Ok(Some(Self { _file: f }))
    }
}

// ── Server Implementation ────────────────────────────────────────────────────

/// Exit codes returned by [`serve_repo`].
pub mod exit_code {
    pub const IDLE: i32 = 0;
    pub const FAILED: i32 = 1;
    pub const USAGE: i32 = 2;
    pub const OCCUPIED: i32 = 3;
}

/// Configuration for running the repo-scoped merge-train coordinator daemon.
#[derive(Debug, Clone)]
pub struct ServeConfig {
    pub repo: PathBuf,
    pub idle_exit: Duration,
    pub queue_config: LandQueueConfig,
}

impl ServeConfig {
    pub fn for_repo(repo: impl Into<PathBuf>) -> Self {
        Self {
            repo: repo.into(),
            idle_exit: DEFAULT_IDLE_EXIT,
            queue_config: LandQueueConfig::default(),
        }
    }
}

struct DaemonState {
    repo_common_dir: PathBuf,
    registry: Arc<LandQueueRegistry>,
    journal: Arc<LandJournal>,
    shutdown: Arc<AtomicBool>,
    active_requests: Arc<AtomicUsize>,
    last_activity_ms: Arc<AtomicU64>,
    started_at: Instant,
}

impl DaemonState {
    fn touch(&self) {
        self.last_activity_ms.store(
            self.started_at.elapsed().as_millis() as u64,
            Ordering::Release,
        );
    }

    fn idle_duration(&self) -> Duration {
        let now_ms = self.started_at.elapsed().as_millis() as u64;
        let last_ms = self.last_activity_ms.load(Ordering::Acquire);
        Duration::from_millis(now_ms.saturating_sub(last_ms))
    }

    fn verify_repo_and_trust(&self, repo_path: &str) -> Result<PathBuf, String> {
        crate::repository_trust::require(Path::new(repo_path))
            .map_err(CommandError::into_message)?;
        let validated = validate_repo(repo_path).map_err(CommandError::into_message)?;
        let common = resolve_git_common_dir(&validated).map_err(CommandError::into_message)?;
        let canon_common = std::fs::canonicalize(&common).unwrap_or(common);
        if canon_common != self.repo_common_dir {
            return Err(format!(
                "Repository {} (common dir {}) does not match coordinator common dir {}",
                repo_path,
                canon_common.display(),
                self.repo_common_dir.display()
            ));
        }
        Ok(validated)
    }

    fn handle_submit_batch<W: Write>(
        &self,
        writer: &mut W,
        repo_path: &str,
        requests: Vec<WireLandRequest>,
    ) -> std::io::Result<()> {
        if let Err(err) = self.verify_repo_and_trust(repo_path) {
            return write_json_frame(writer, &ServerFrame::Error { message: err });
        }

        // Enforce harness::guard_command policy checks on every mutating RPC
        // before acknowledging or modifying any Git ref.
        for req in &requests {
            let merge_flag = if req.squash { "--squash" } else { "--no-edit" };
            if let Err(err) =
                crate::harness::guard_command(repo_path, &["git", "merge", merge_flag, &req.branch])
            {
                return write_json_frame(
                    writer,
                    &ServerFrame::Error {
                        message: format!("policy denied landing branch {:?}: {err}", req.branch),
                    },
                );
            }
        }

        // Persist in WAL journal BEFORE acknowledging acceptance.
        let batch_id = next_id("batch");
        let entry_ids = match self
            .journal
            .record_batch_accepted(&batch_id, repo_path, &requests)
        {
            Ok(ids) => ids,
            Err(err) => {
                return write_json_frame(
                    writer,
                    &ServerFrame::Error {
                        message: format!("failed to persist batch journal: {}", err.message()),
                    },
                );
            }
        };

        write_json_frame(
            writer,
            &ServerFrame::BatchAccepted {
                batch_id: batch_id.clone(),
                entry_ids: entry_ids.clone(),
            },
        )?;

        for id in &entry_ids {
            let _ = self.journal.mark_in_flight(id);
        }

        let land_reqs: Vec<LandRequest> = requests.into_iter().map(LandRequest::from).collect();
        let outcomes = self.registry.submit_batch(land_reqs);

        for (id, outcome) in entry_ids.iter().zip(outcomes.iter()) {
            let json = serde_json::to_string(outcome).unwrap_or_default();
            if outcome.is_ok() {
                let _ = self.journal.mark_completed(id, &json);
            } else {
                let _ = self.journal.mark_failed(id, &json);
            }
        }

        write_json_frame(writer, &ServerFrame::BatchResult { batch_id, outcomes })
    }

    fn handle_land_proposal<W: Write>(
        &self,
        writer: &mut W,
        repo_path: &str,
        request: LandProposalRequest,
    ) -> std::io::Result<()> {
        let validated_repo = match self.verify_repo_and_trust(repo_path) {
            Ok(r) => r,
            Err(err) => {
                return write_json_frame(writer, &ServerFrame::Error { message: err });
            }
        };

        // Policy check before acknowledging or mutating.
        if let Err(err) = crate::harness::guard_command(
            repo_path,
            &["git", "merge", "--no-edit", &request.proposal_ref],
        ) {
            return write_json_frame(
                writer,
                &ServerFrame::Error {
                    message: format!(
                        "policy denied landing proposal {:?}: {err}",
                        request.proposal_ref
                    ),
                },
            );
        }

        // Persist in WAL journal BEFORE acknowledging acceptance.
        let entry_id = match self.journal.record_proposal_accepted(repo_path, &request) {
            Ok(id) => id,
            Err(err) => {
                return write_json_frame(
                    writer,
                    &ServerFrame::Error {
                        message: format!("failed to persist proposal journal: {}", err.message()),
                    },
                );
            }
        };

        write_json_frame(
            writer,
            &ServerFrame::ProposalAccepted {
                entry_id: entry_id.clone(),
            },
        )?;

        let _ = self.journal.mark_in_flight(&entry_id);
        let outcome = land_proposal(&validated_repo, &request).map_err(CommandError::into_message);
        let json = serde_json::to_string(&outcome).unwrap_or_default();
        if outcome.is_ok() {
            let _ = self.journal.mark_completed(&entry_id, &json);
        } else {
            let _ = self.journal.mark_failed(&entry_id, &json);
        }

        write_json_frame(writer, &ServerFrame::ProposalResult { entry_id, outcome })
    }
}

fn handle_client_io<R: Read, W: Write>(state: Arc<DaemonState>, reader: R, mut writer: W) {
    struct ActiveGuard(Arc<DaemonState>);
    impl Drop for ActiveGuard {
        fn drop(&mut self) {
            self.0.active_requests.fetch_sub(1, Ordering::AcqRel);
            self.0.touch();
        }
    }

    state.active_requests.fetch_add(1, Ordering::AcqRel);
    state.touch();
    let _guard = ActiveGuard(Arc::clone(&state));

    let mut buf_reader = BufReader::new(reader);

    // Step 1: Mandatory protocol version handshake.
    let hello: ClientFrame = match read_json_frame(&mut buf_reader) {
        Ok(Some(frame)) => frame,
        _ => return,
    };
    match hello {
        ClientFrame::Hello {
            protocol_version,
            client_kind: _,
            repo_path: _,
        } => {
            if protocol_version != PROTOCOL_VERSION {
                let _ = write_json_frame(
                    &mut writer,
                    &ServerFrame::HelloAck {
                        protocol_version: PROTOCOL_VERSION,
                        daemon_pid: std::process::id(),
                        ok: false,
                        error: Some(protocol_mismatch_message(
                            protocol_version,
                            PROTOCOL_VERSION,
                        )),
                    },
                );
                return;
            }
            if write_json_frame(
                &mut writer,
                &ServerFrame::HelloAck {
                    protocol_version: PROTOCOL_VERSION,
                    daemon_pid: std::process::id(),
                    ok: true,
                    error: None,
                },
            )
            .is_err()
            {
                return;
            }
        }
        _ => {
            let _ = write_json_frame(
                &mut writer,
                &ServerFrame::Error {
                    message: "expected Hello handshake as first IPC frame".to_string(),
                },
            );
            return;
        }
    }

    // Step 2: Process RPC frames on this connection.
    while let Ok(Some(frame)) = read_json_frame::<_, ClientFrame>(&mut buf_reader) {
        state.touch();
        let write_res = match frame {
            ClientFrame::Hello { .. } => write_json_frame(
                &mut writer,
                &ServerFrame::Error {
                    message: "duplicate Hello frame".to_string(),
                },
            ),
            ClientFrame::SubmitBatch {
                repo_path,
                requests,
            } => state.handle_submit_batch(&mut writer, &repo_path, requests),
            ClientFrame::LandProposal { repo_path, request } => {
                state.handle_land_proposal(&mut writer, &repo_path, request)
            }
            ClientFrame::Ping => write_json_frame(
                &mut writer,
                &ServerFrame::Pong {
                    daemon_pid: std::process::id(),
                    protocol_version: PROTOCOL_VERSION,
                    active_lanes: state.registry.active_lane_count(),
                    warm_key_states: state.registry.key_state_count(),
                    idle_ms: state.idle_duration().as_millis() as u64,
                },
            ),
            ClientFrame::Shutdown => {
                state.shutdown.store(true, Ordering::Release);
                let _ = write_json_frame(&mut writer, &ServerFrame::ShutdownAck);
                break;
            }
        };
        state.touch();
        if write_res.is_err() {
            break;
        }
    }
}

/// Runs the repo-scoped coordinator daemon until idle timeout or shutdown signal.
pub fn serve_repo(config: ServeConfig) -> i32 {
    match serve_repo_inner(config, None) {
        Ok(code) => code,
        Err(err) => {
            log::error!("waylode land-daemon failed: {}", err.message());
            eprintln!("waylode land-daemon: {}", err.message());
            exit_code::FAILED
        }
    }
}

fn serve_repo_inner(
    config: ServeConfig,
    ready_signal: Option<std::sync::mpsc::Sender<Result<ReplayReport, String>>>,
) -> Result<i32, CommandError> {
    let common = resolve_git_common_dir(&config.repo)?;
    let canon_common = std::fs::canonicalize(&common).unwrap_or(common);
    let dir = canon_common.join("gitpulse").join("land-ipc");

    if let Err(err) = validate_socket_dir(&dir) {
        if let Some(tx) = ready_signal {
            let _ = tx.send(Err(err.message().to_string()));
        }
        return Err(err);
    }

    let Some(_lock) = DaemonLock::try_acquire(&dir)? else {
        if let Some(tx) = ready_signal {
            let _ = tx.send(Ok(ReplayReport::default()));
        }
        return Ok(exit_code::OCCUPIED);
    };

    let journal = Arc::new(LandJournal::open(&dir)?);
    let registry = Arc::new(LandQueueRegistry::new(config.queue_config));

    // Crash recovery: reconcile completed entries against `land_identities` and
    // replay unfinished entries before serving new traffic.
    let replay_report = journal.replay_incomplete(&registry)?;
    if replay_report.inspected > 0 {
        log::info!(
            "land-daemon startup journal replay for {}: inspected={}, reconciled={}, replayed_ok={}, replayed_failed={}",
            canon_common.display(),
            replay_report.inspected,
            replay_report.reconciled_completed,
            replay_report.replayed_completed,
            replay_report.replayed_failed
        );
    }

    let state = Arc::new(DaemonState {
        repo_common_dir: canon_common,
        registry: Arc::clone(&registry),
        journal,
        shutdown: Arc::new(AtomicBool::new(false)),
        active_requests: Arc::new(AtomicUsize::new(0)),
        last_activity_ms: Arc::new(AtomicU64::new(0)),
        started_at: Instant::now(),
    });

    let code = serve_platform(
        &dir,
        &config.repo,
        config.idle_exit,
        state,
        ready_signal,
        replay_report,
    )?;
    registry.close();
    Ok(code)
}

#[cfg(unix)]
fn serve_platform(
    dir: &Path,
    _repo: &Path,
    idle_exit: Duration,
    state: Arc<DaemonState>,
    ready_signal: Option<std::sync::mpsc::Sender<Result<ReplayReport, String>>>,
    replay_report: ReplayReport,
) -> Result<i32, CommandError> {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    let sock_path = dir.join("land.sock");
    if let Ok(meta) = std::fs::symlink_metadata(&sock_path) {
        if meta.file_type().is_symlink() {
            return Err(CommandError::plain(format!(
                "Refusing symlinked IPC socket path: {}",
                sock_path.display()
            )));
        }
        let _ = std::fs::remove_file(&sock_path);
    }

    let listener = UnixListener::bind(&sock_path).map_err(|e| {
        CommandError::plain(format!(
            "Failed to bind IPC Unix socket {}: {e}",
            sock_path.display()
        ))
    })?;
    std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(0o600)).map_err(|e| {
        CommandError::plain(format!(
            "Failed to restrict IPC socket permissions on {}: {e}",
            sock_path.display()
        ))
    })?;
    listener.set_nonblocking(true).map_err(|e| {
        CommandError::plain(format!("Failed to set non-blocking IPC listener: {e}"))
    })?;

    if let Some(tx) = ready_signal {
        let _ = tx.send(Ok(replay_report));
    }

    while !state.shutdown.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _addr)) => {
                let _ = stream.set_nonblocking(false);
                let reader = match stream.try_clone() {
                    Ok(r) => r,
                    Err(_) => continue,
                };
                let st = Arc::clone(&state);
                std::thread::spawn(move || handle_client_io(st, reader, stream));
            }
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                if state.active_requests.load(Ordering::Acquire) == 0
                    && state.idle_duration() >= idle_exit
                {
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(err) => {
                log::warn!("land-daemon accept error: {err}");
                std::thread::sleep(Duration::from_millis(50));
            }
        }
    }

    let _ = std::fs::remove_file(&sock_path);
    Ok(exit_code::IDLE)
}

#[cfg(windows)]
fn serve_platform(
    _dir: &Path,
    repo: &Path,
    idle_exit: Duration,
    state: Arc<DaemonState>,
    ready_signal: Option<std::sync::mpsc::Sender<Result<ReplayReport, String>>>,
    replay_report: ReplayReport,
) -> Result<i32, CommandError> {
    use tokio::net::windows::named_pipe::ServerOptions;

    let pipe = pipe_name(repo)?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| CommandError::plain(format!("build tokio runtime for named pipe: {e}")))?;

    rt.block_on(async move {
        let mut server = ServerOptions::new()
            .first_pipe_instance(true)
            .reject_remote_clients(true)
            .create(&pipe)
            .map_err(|e| {
                CommandError::plain(format!("Failed to create Windows named pipe {pipe}: {e}"))
            })?;

        if let Some(tx) = ready_signal {
            let _ = tx.send(Ok(replay_report));
        }

        while !state.shutdown.load(Ordering::Acquire) {
            match tokio::time::timeout(Duration::from_millis(50), server.connect()).await {
                Ok(Ok(())) => {
                    let connected = server;
                    server = ServerOptions::new()
                        .reject_remote_clients(true)
                        .create(&pipe)
                        .map_err(|e| {
                            CommandError::plain(format!(
                                "Failed to create next Windows named pipe instance {pipe}: {e}"
                            ))
                        })?;
                    let st = Arc::clone(&state);
                    tokio::spawn(async move {
                        handle_windows_pipe_client(st, connected).await;
                    });
                }
                Ok(Err(err)) => {
                    log::warn!("land-daemon named pipe accept error: {err}");
                }
                Err(_) => {
                    if state.active_requests.load(Ordering::Acquire) == 0
                        && state.idle_duration() >= idle_exit
                    {
                        break;
                    }
                }
            }
        }
        Ok(exit_code::IDLE)
    })
}

#[cfg(windows)]
async fn handle_windows_pipe_client(
    state: Arc<DaemonState>,
    mut pipe: tokio::net::windows::named_pipe::NamedPipeServer,
) {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as AsyncBufReader};

    state.active_requests.fetch_add(1, Ordering::AcqRel);
    state.touch();

    let (read_half, mut write_half) = tokio::io::split(pipe);
    let mut reader = AsyncBufReader::new(read_half);
    let mut line = String::new();
    let ok = match reader.read_line(&mut line).await {
        Ok(n) if n > 0 => match serde_json::from_str::<ClientFrame>(line.trim()) {
            Ok(ClientFrame::Hello {
                protocol_version, ..
            }) if protocol_version == PROTOCOL_VERSION => {
                let ack = ServerFrame::HelloAck {
                    protocol_version: PROTOCOL_VERSION,
                    daemon_pid: std::process::id(),
                    ok: true,
                    error: None,
                };
                if let Ok(mut bytes) = serde_json::to_vec(&ack) {
                    bytes.push(b'\n');
                    write_half.write_all(&bytes).await.is_ok()
                } else {
                    false
                }
            }
            Ok(ClientFrame::Hello {
                protocol_version, ..
            }) => {
                let ack = ServerFrame::HelloAck {
                    protocol_version: PROTOCOL_VERSION,
                    daemon_pid: std::process::id(),
                    ok: false,
                    error: Some(protocol_mismatch_message(
                        protocol_version,
                        PROTOCOL_VERSION,
                    )),
                };
                if let Ok(mut bytes) = serde_json::to_vec(&ack) {
                    bytes.push(b'\n');
                    let _ = write_half.write_all(&bytes).await;
                }
                false
            }
            _ => false,
        },
        _ => false,
    };

    if ok {
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    state.touch();
                    let Ok(frame) = serde_json::from_str::<ClientFrame>(line.trim()) else {
                        break;
                    };
                    let st = Arc::clone(&state);
                    let response_bytes = tokio::task::spawn_blocking(move || {
                        let mut out = Vec::new();
                        match frame {
                            ClientFrame::SubmitBatch {
                                repo_path,
                                requests,
                            } => {
                                let _ = st.handle_submit_batch(&mut out, &repo_path, requests);
                            }
                            ClientFrame::LandProposal { repo_path, request } => {
                                let _ = st.handle_land_proposal(&mut out, &repo_path, request);
                            }
                            ClientFrame::Ping => {
                                let _ = write_json_frame(
                                    &mut out,
                                    &ServerFrame::Pong {
                                        daemon_pid: std::process::id(),
                                        protocol_version: PROTOCOL_VERSION,
                                        active_lanes: st.registry.active_lane_count(),
                                        warm_key_states: st.registry.key_state_count(),
                                        idle_ms: st.idle_duration().as_millis() as u64,
                                    },
                                );
                            }
                            ClientFrame::Shutdown => {
                                st.shutdown.store(true, Ordering::Release);
                                let _ = write_json_frame(&mut out, &ServerFrame::ShutdownAck);
                            }
                            ClientFrame::Hello { .. } => {
                                let _ = write_json_frame(
                                    &mut out,
                                    &ServerFrame::Error {
                                        message: "duplicate Hello frame".to_string(),
                                    },
                                );
                            }
                        }
                        out
                    })
                    .await
                    .unwrap_or_default();
                    if response_bytes.is_empty()
                        || write_half.write_all(&response_bytes).await.is_err()
                    {
                        break;
                    }
                    state.touch();
                }
            }
        }
    }

    state.active_requests.fetch_sub(1, Ordering::AcqRel);
    state.touch();
}

// ── IPC Client & Auto-Spawn Bootstrap ────────────────────────────────────────

/// Connected client session to the repo-scoped merge-train coordinator daemon.
pub struct DaemonClient {
    #[cfg(unix)]
    reader: BufReader<std::os::unix::net::UnixStream>,
    #[cfg(unix)]
    writer: std::os::unix::net::UnixStream,
    #[cfg(windows)]
    reader: BufReader<File>,
    #[cfg(windows)]
    writer: File,
    pub daemon_pid: u32,
}

impl DaemonClient {
    /// Connects to an already-running coordinator daemon and performs the
    /// protocol version handshake with `protocol_version`.
    pub fn connect_with_version(
        repo: &Path,
        client_kind: &str,
        protocol_version: u32,
    ) -> Result<Self, ConnectError> {
        let repo_str = repo
            .to_str()
            .ok_or_else(|| ConnectError::Fatal("repository path is not valid UTF-8".into()))?
            .to_string();

        #[cfg(unix)]
        let (mut reader, mut writer) = {
            let sock = socket_path(repo).map_err(|e| ConnectError::Fatal(e.into_message()))?;
            let stream =
                std::os::unix::net::UnixStream::connect(&sock).map_err(|e| match e.kind() {
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => {
                        ConnectError::Unavailable(e.to_string())
                    }
                    _ => ConnectError::Fatal(format!(
                        "Failed to connect to IPC socket {}: {e}",
                        sock.display()
                    )),
                })?;
            let read_stream = stream
                .try_clone()
                .map_err(|e| ConnectError::Fatal(format!("clone UnixStream: {e}")))?;
            (BufReader::new(read_stream), stream)
        };

        #[cfg(windows)]
        let (mut reader, mut writer) = {
            let pipe = pipe_name(repo).map_err(|e| ConnectError::Fatal(e.into_message()))?;
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&pipe)
                .map_err(|e| match e.kind() {
                    std::io::ErrorKind::NotFound => ConnectError::Unavailable(e.to_string()),
                    _ => ConnectError::Fatal(format!("Failed to open named pipe {pipe}: {e}")),
                })?;
            let read_file = file
                .try_clone()
                .map_err(|e| ConnectError::Fatal(format!("clone pipe handle: {e}")))?;
            (BufReader::new(read_file), file)
        };

        write_json_frame(
            &mut writer,
            &ClientFrame::Hello {
                protocol_version,
                client_kind: client_kind.to_string(),
                repo_path: repo_str,
            },
        )
        .map_err(|e| ConnectError::Unavailable(format!("handshake write failed: {e}")))?;

        let ack: ServerFrame = read_json_frame(&mut reader)
            .map_err(|e| ConnectError::Fatal(format!("handshake read failed: {e}")))?
            .ok_or_else(|| {
                ConnectError::Unavailable("daemon closed connection during handshake".into())
            })?;

        match ack {
            ServerFrame::HelloAck {
                protocol_version: server_ver,
                daemon_pid,
                ok,
                error,
            } => {
                if !ok || server_ver != protocol_version {
                    return Err(ConnectError::ProtocolMismatch(error.unwrap_or_else(|| {
                        protocol_mismatch_message(protocol_version, server_ver)
                    })));
                }
                Ok(Self {
                    reader,
                    writer,
                    daemon_pid,
                })
            }
            ServerFrame::Error { message } => Err(ConnectError::Fatal(message)),
            other => Err(ConnectError::Fatal(format!(
                "unexpected handshake response: {other:?}"
            ))),
        }
    }

    /// Connects to the repo-scoped coordinator daemon, auto-spawning it on demand
    /// if no coordinator is currently listening.
    pub fn connect_or_spawn(repo: &Path, client_kind: &str) -> Result<Self, CommandError> {
        // Validate socket directory before attempting to spawn or connect.
        let dir = daemon_dir(repo)?;
        validate_socket_dir(&dir)?;

        match Self::connect_with_version(repo, client_kind, PROTOCOL_VERSION) {
            Ok(client) => return Ok(client),
            Err(ConnectError::ProtocolMismatch(msg)) => return Err(CommandError::plain(msg)),
            Err(ConnectError::Fatal(msg)) => return Err(CommandError::plain(msg)),
            Err(ConnectError::Unavailable(_)) => {}
        }

        spawn_daemon_for_repo(repo)?;

        let deadline = Instant::now() + START_DEADLINE;
        let mut backoff = Duration::from_millis(15);
        loop {
            match Self::connect_with_version(repo, client_kind, PROTOCOL_VERSION) {
                Ok(client) => return Ok(client),
                Err(ConnectError::ProtocolMismatch(msg)) => return Err(CommandError::plain(msg)),
                Err(ConnectError::Fatal(msg)) => return Err(CommandError::plain(msg)),
                Err(ConnectError::Unavailable(reason)) => {
                    if Instant::now() >= deadline {
                        return Err(CommandError::plain(format!(
                            "Timed out waiting for merge-train coordinator daemon for {}: {reason}",
                            repo.display()
                        )));
                    }
                    std::thread::sleep(backoff);
                    backoff = (backoff * 2).min(Duration::from_millis(150));
                }
            }
        }
    }

    pub fn ping(&mut self) -> Result<(u32, u32, usize, usize, u64), CommandError> {
        write_json_frame(&mut self.writer, &ClientFrame::Ping)
            .map_err(|e| CommandError::plain(format!("IPC ping write failed: {e}")))?;
        match read_json_frame::<_, ServerFrame>(&mut self.reader)
            .map_err(|e| CommandError::plain(format!("IPC ping read failed: {e}")))?
        {
            Some(ServerFrame::Pong {
                daemon_pid,
                protocol_version,
                active_lanes,
                warm_key_states,
                idle_ms,
            }) => Ok((
                daemon_pid,
                protocol_version,
                active_lanes,
                warm_key_states,
                idle_ms,
            )),
            Some(ServerFrame::Error { message }) => Err(CommandError::plain(message)),
            other => Err(CommandError::plain(format!(
                "unexpected IPC ping response: {other:?}"
            ))),
        }
    }

    pub fn submit_batch(
        &mut self,
        repo_path: &str,
        requests: Vec<WireLandRequest>,
    ) -> Result<Vec<Result<LandOutcome, LandError>>, CommandError> {
        write_json_frame(
            &mut self.writer,
            &ClientFrame::SubmitBatch {
                repo_path: repo_path.to_string(),
                requests,
            },
        )
        .map_err(|e| CommandError::plain(format!("IPC submit_batch write failed: {e}")))?;

        loop {
            match read_json_frame::<_, ServerFrame>(&mut self.reader)
                .map_err(|e| CommandError::plain(format!("IPC submit_batch read failed: {e}")))?
            {
                Some(ServerFrame::BatchAccepted { .. }) => {
                    // Durably journaled; wait for execution outcomes.
                    continue;
                }
                Some(ServerFrame::BatchResult { outcomes, .. }) => return Ok(outcomes),
                Some(ServerFrame::Error { message }) => return Err(CommandError::plain(message)),
                None => {
                    return Err(CommandError::plain(
                        "merge-train coordinator closed connection before returning batch outcomes",
                    ));
                }
                other => {
                    return Err(CommandError::plain(format!(
                        "unexpected IPC submit_batch response: {other:?}"
                    )));
                }
            }
        }
    }

    pub fn land_proposal(
        &mut self,
        repo_path: &str,
        request: LandProposalRequest,
    ) -> Result<LandProposalOutcome, CommandError> {
        write_json_frame(
            &mut self.writer,
            &ClientFrame::LandProposal {
                repo_path: repo_path.to_string(),
                request,
            },
        )
        .map_err(|e| CommandError::plain(format!("IPC land_proposal write failed: {e}")))?;

        loop {
            match read_json_frame::<_, ServerFrame>(&mut self.reader)
                .map_err(|e| CommandError::plain(format!("IPC land_proposal read failed: {e}")))?
            {
                Some(ServerFrame::ProposalAccepted { .. }) => continue,
                Some(ServerFrame::ProposalResult { outcome, .. }) => {
                    return outcome.map_err(CommandError::plain);
                }
                Some(ServerFrame::Error { message }) => return Err(CommandError::plain(message)),
                None => {
                    return Err(CommandError::plain(
                        "merge-train coordinator closed connection before returning proposal outcome",
                    ));
                }
                other => {
                    return Err(CommandError::plain(format!(
                        "unexpected IPC land_proposal response: {other:?}"
                    )));
                }
            }
        }
    }

    pub fn shutdown(&mut self) -> Result<(), CommandError> {
        write_json_frame(&mut self.writer, &ClientFrame::Shutdown)
            .map_err(|e| CommandError::plain(format!("IPC shutdown write failed: {e}")))?;
        let _ = read_json_frame::<_, ServerFrame>(&mut self.reader);
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectError {
    Unavailable(String),
    ProtocolMismatch(String),
    Fatal(String),
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unavailable(m) | Self::ProtocolMismatch(m) | Self::Fatal(m) => f.write_str(m),
        }
    }
}

/// High-level helper used by desktop (`cmd_worktree_merge_batch`), MCP
/// (`handle_worktree_merge_batch`), and CLI (`waylode-worktree land-batch`) to
/// submit a batch through the repo-scoped IPC coordinator daemon with
/// auto-spawn bootstrap.
pub fn submit_batch_via_daemon(
    repo: &Path,
    client_kind: &str,
    requests: Vec<LandRequest>,
) -> Vec<Result<LandOutcome, LandError>> {
    if requests.is_empty() {
        return Vec::new();
    }
    let count = requests.len();
    let repo_str = match repo.to_str() {
        Some(s) => s,
        None => {
            return (0..count)
                .map(|_| {
                    Err(LandError::InvalidArgument {
                        message: "repository path is not valid UTF-8".to_string(),
                    })
                })
                .collect();
        }
    };
    let wire_reqs: Vec<WireLandRequest> = requests.iter().map(WireLandRequest::from).collect();
    let mut client = match DaemonClient::connect_or_spawn(repo, client_kind) {
        Ok(c) => c,
        Err(err) => {
            let msg = err.into_message();
            return (0..count)
                .map(|_| {
                    Err(LandError::Failed {
                        message: msg.clone(),
                    })
                })
                .collect();
        }
    };
    match client.submit_batch(repo_str, wire_reqs) {
        Ok(outcomes) => outcomes,
        Err(err) => {
            let msg = err.into_message();
            (0..count)
                .map(|_| {
                    Err(LandError::Failed {
                        message: msg.clone(),
                    })
                })
                .collect()
        }
    }
}

/// High-level helper used by desktop (`cmd_land_conflict_proposal`), MCP
/// (`waylode_land_proposals` action `"land"`), and CLI (`waylode-worktree
/// proposals land`) to verify and land a conflict proposal through the
/// repo-scoped IPC coordinator daemon with auto-spawn bootstrap.
pub fn land_proposal_via_daemon(
    repo: &Path,
    client_kind: &str,
    request: &LandProposalRequest,
) -> Result<LandProposalOutcome, CommandError> {
    let repo_str = repo
        .to_str()
        .ok_or_else(|| CommandError::plain("repository path is not valid UTF-8"))?;
    let mut client = DaemonClient::connect_or_spawn(repo, client_kind)?;
    client.land_proposal(repo_str, request.clone())
}

// ── Auto-Spawn Discovery ─────────────────────────────────────────────────────

fn configured_idle_exit() -> Duration {
    std::env::var(DAEMON_IDLE_MS_ENV)
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_millis)
        .map(|d| d.clamp(MIN_IDLE_EXIT, MAX_IDLE_EXIT))
        .unwrap_or(DEFAULT_IDLE_EXIT)
}

fn find_daemon_command(repo: &Path) -> Option<(PathBuf, Vec<String>)> {
    let repo_str = repo.to_str()?.to_string();
    let idle_ms = configured_idle_exit().as_millis().to_string();

    if let Ok(explicit) = std::env::var(DAEMON_BIN_ENV) {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            let name = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            let args = if name == "wayloded" {
                vec![
                    "--land-daemon".into(),
                    "--repo".into(),
                    repo_str,
                    "--idle-exit-ms".into(),
                    idle_ms,
                ]
            } else {
                vec![
                    "land-daemon".into(),
                    "--repo".into(),
                    repo_str,
                    "--idle-exit-ms".into(),
                    idle_ms,
                ]
            };
            return Some((path, args));
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        let suffix = std::env::consts::EXE_SUFFIX;
        if let Some(parent) = exe.parent() {
            let sibling_wayloded = parent.join(format!("wayloded{suffix}"));
            if sibling_wayloded.is_file() {
                return Some((
                    sibling_wayloded,
                    vec![
                        "--land-daemon".into(),
                        "--repo".into(),
                        repo_str,
                        "--idle-exit-ms".into(),
                        idle_ms,
                    ],
                ));
            }
        }
        let stem = exe.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
        if matches!(stem, "waylode-worktree" | "waylode-mcp") {
            return Some((
                exe,
                vec![
                    "land-daemon".into(),
                    "--repo".into(),
                    repo_str,
                    "--idle-exit-ms".into(),
                    idle_ms,
                ],
            ));
        }
        if stem == "wayloded" {
            return Some((
                exe,
                vec![
                    "--land-daemon".into(),
                    "--repo".into(),
                    repo_str,
                    "--idle-exit-ms".into(),
                    idle_ms,
                ],
            ));
        }
    }

    // Search PATH for `wayloded`.
    if let Some(paths) = std::env::var_os("PATH") {
        let suffix = std::env::consts::EXE_SUFFIX;
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(format!("wayloded{suffix}"));
            if candidate.is_file() {
                return Some((
                    candidate,
                    vec![
                        "--land-daemon".into(),
                        "--repo".into(),
                        repo_str,
                        "--idle-exit-ms".into(),
                        idle_ms,
                    ],
                ));
            }
        }
    }

    None
}

fn spawn_daemon_for_repo(repo: &Path) -> Result<(), CommandError> {
    if let Some((bin, args)) = find_daemon_command(repo) {
        let mut cmd = Command::new(&bin);
        cmd.args(&args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // SAFETY: setsid() is async-signal-safe and detaches the daemon
            // into its own session so short-lived CLI callers can exit cleanly.
            unsafe {
                cmd.pre_exec(|| {
                    let _ = libc::setsid();
                    Ok(())
                });
            }
        }

        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
        }

        cmd.spawn().map_err(|e| {
            CommandError::plain(format!(
                "Failed to auto-spawn merge-train coordinator {}: {e}",
                bin.display()
            ))
        })?;
        return Ok(());
    }

    // Fallback for test-runner binaries (`cargo test`) where `wayloded` is not
    // installed alongside the test executable: start an in-process coordinator
    // thread bound to the real repo-scoped IPC socket so IPC, permissions,
    // journal, and batch coalescing are still fully exercised.
    let repo_owned = repo.to_path_buf();
    let idle_exit = configured_idle_exit().min(Duration::from_secs(5));
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = serve_repo_inner(
            ServeConfig {
                repo: repo_owned,
                idle_exit,
                queue_config: LandQueueConfig::default(),
            },
            Some(tx),
        );
    });
    match rx.recv_timeout(START_DEADLINE) {
        Ok(Ok(_)) => Ok(()),
        Ok(Err(msg)) => Err(CommandError::plain(msg)),
        Err(_) => Err(CommandError::plain(
            "Timed out starting in-process merge-train coordinator",
        )),
    }
}

/// Starts a background coordinator daemon thread for tests and waits until its
/// IPC socket is bound and startup journal replay has completed.
#[cfg(test)]
pub(crate) fn spawn_test_daemon(
    repo: &Path,
    idle_exit: Duration,
    queue_config: LandQueueConfig,
) -> Result<(ReplayReport, std::thread::JoinHandle<i32>), CommandError> {
    let repo_owned = repo.to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        serve_repo_inner(
            ServeConfig {
                repo: repo_owned,
                idle_exit,
                queue_config,
            },
            Some(tx),
        )
        .unwrap_or(exit_code::FAILED)
    });
    let report = rx
        .recv_timeout(START_DEADLINE)
        .map_err(|_| CommandError::plain("test daemon timed out before ready"))?
        .map_err(CommandError::plain)?;
    Ok((report, handle))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::land_proposals::{
        create_proposal, read_proposal_by_ref, CreateProposalRequest, ProposedFileInput,
    };
    use crate::ledger::land_identity::record_land_identity;

    fn init_repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path().canonicalize().unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        crate::test_support::git_in(&repo, &["config", "user.name", "Test"]);
        crate::test_support::git_in(&repo, &["config", "user.email", "test@example.com"]);
        crate::test_support::git_in(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "base.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "initial"]);
        crate::test_support::trust_repo(&repo);
        (dir, repo)
    }

    fn create_branch_with_file(repo: &Path, branch: &str, file: &str, body: &str) -> String {
        crate::test_support::git_in(repo, &["checkout", "-b", branch, "main"]);
        std::fs::write(repo.join(file), body).unwrap();
        crate::test_support::git_in(repo, &["add", file]);
        crate::test_support::git_in(repo, &["commit", "-m", &format!("add {file}")]);
        let oid = git_text(repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        crate::test_support::git_in(repo, &["checkout", "main"]);
        oid
    }

    #[test]
    fn concurrent_clients_coalesce_into_single_batch_over_ipc() {
        let (_dir, repo) = init_repo();
        let oid_a = create_branch_with_file(&repo, "feat/a", "a.txt", "alpha\n");
        let oid_b = create_branch_with_file(&repo, "feat/b", "b.txt", "beta\n");

        // Give the batch window enough room for two threads to coalesce reliably.
        let cfg = LandQueueConfig {
            window: Duration::from_millis(80),
            ..LandQueueConfig::default()
        };
        let (_replay, handle) =
            spawn_test_daemon(&repo, Duration::from_secs(5), cfg).expect("spawn test daemon");

        let repo_a = repo.clone();
        let repo_b = repo.clone();
        let t1 = std::thread::spawn(move || {
            submit_batch_via_daemon(
                &repo_a,
                "cli",
                vec![LandRequest::new(&repo_a, "feat/a", "main", &oid_a)],
            )
        });
        let t2 = std::thread::spawn(move || {
            submit_batch_via_daemon(
                &repo_b,
                "mcp",
                vec![LandRequest::new(&repo_b, "feat/b", "main", &oid_b)],
            )
        });

        let res_a = t1.join().unwrap().pop().unwrap().expect("feat/a landed");
        let res_b = t2.join().unwrap().pop().unwrap().expect("feat/b landed");

        assert_eq!(res_a.batch_tip, res_b.batch_tip);
        assert!(
            res_a.telemetry.batch_size >= 2 && res_b.telemetry.batch_size >= 2,
            "expected concurrent IPC clients to coalesce into one batch, got a={:?}, b={:?}",
            res_a.telemetry,
            res_b.telemetry
        );

        let mut client = DaemonClient::connect_or_spawn(&repo, "test").unwrap();
        client.shutdown().unwrap();
        let _ = handle.join();
    }

    #[test]
    fn restart_replays_incomplete_journal_and_reconciles_land_identities() {
        let (_dir, repo) = init_repo();
        let oid_done = create_branch_with_file(&repo, "feat/done", "done.txt", "done\n");
        let oid_pending =
            create_branch_with_file(&repo, "feat/pending", "pending.txt", "pending\n");

        // Simulate `feat/done` having already landed onto main before the crash.
        crate::test_support::git_in(
            &repo,
            &["merge", "--no-ff", "-m", "merge done", "feat/done"],
        );
        let done_landed_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();
        record_land_identity(&repo, "refs/heads/main", &oid_done, &done_landed_oid)
            .expect("record_land_identity");

        // Pre-populate the WAL journal as if the previous daemon was force-killed
        // after accepting both requests and before marking either completed.
        let ddir = daemon_dir(&repo).unwrap();
        validate_socket_dir(&ddir).unwrap();
        let journal = LandJournal::open(&ddir).unwrap();
        let repo_str = repo.to_str().unwrap();
        let ids = journal
            .record_batch_accepted(
                "crash-batch-1",
                repo_str,
                &[
                    WireLandRequest::from(&LandRequest::new(&repo, "feat/done", "main", &oid_done)),
                    WireLandRequest::from(&LandRequest::new(
                        &repo,
                        "feat/pending",
                        "main",
                        &oid_pending,
                    )),
                ],
            )
            .unwrap();
        journal.mark_in_flight(&ids[0]).unwrap();

        // Start a fresh coordinator daemon; startup replay should reconcile `feat/done`
        // against `land_identities` and replay `feat/pending`.
        let (replay, handle) =
            spawn_test_daemon(&repo, Duration::from_secs(5), LandQueueConfig::default())
                .expect("spawn recovered daemon");

        assert_eq!(replay.inspected, 2);
        assert_eq!(replay.reconciled_completed, 1);
        assert_eq!(replay.replayed_completed, 1);
        assert_eq!(replay.replayed_failed, 0);

        let entry_done = journal.get_entry(&ids[0]).unwrap().unwrap();
        let entry_pending = journal.get_entry(&ids[1]).unwrap().unwrap();
        assert_eq!(entry_done.status, "completed");
        assert_eq!(entry_pending.status, "completed");

        // Confirm `pending.txt` is now on `main`.
        assert!(repo.join("pending.txt").exists());

        let mut client = DaemonClient::connect_or_spawn(&repo, "test").unwrap();
        client.shutdown().unwrap();
        let _ = handle.join();
    }

    #[test]
    fn protocol_version_mismatch_fails_fast_with_restart_message() {
        let (_dir, repo) = init_repo();
        let (_replay, handle) =
            spawn_test_daemon(&repo, Duration::from_secs(5), LandQueueConfig::default())
                .expect("spawn daemon");

        let err = DaemonClient::connect_with_version(&repo, "cli", PROTOCOL_VERSION + 99)
            .err()
            .expect("expected protocol mismatch");
        match err {
            ConnectError::ProtocolMismatch(msg) => {
                assert!(
                    msg.contains("protocol version mismatch") && msg.contains("Restart"),
                    "unexpected mismatch message: {msg}"
                );
            }
            other => panic!("expected ProtocolMismatch, got {other:?}"),
        }

        let mut client = DaemonClient::connect_or_spawn(&repo, "test").unwrap();
        client.shutdown().unwrap();
        let _ = handle.join();
    }

    #[cfg(unix)]
    #[test]
    fn rejects_world_readable_and_symlinked_socket_directories() {
        use std::os::unix::fs::PermissionsExt;

        // 1. World-readable socket directory (0o755)
        let (_dir1, repo1) = init_repo();
        let sock_dir1 = daemon_dir(&repo1).unwrap();
        std::fs::create_dir_all(&sock_dir1).unwrap();
        std::fs::set_permissions(&sock_dir1, std::fs::Permissions::from_mode(0o755)).unwrap();
        let err1 = validate_socket_dir(&sock_dir1)
            .expect_err("world-readable socket dir must be rejected");
        assert!(
            err1.message().contains("world-readable"),
            "unexpected error: {}",
            err1.message()
        );

        // 2. Symlinked socket directory
        let (_dir2, repo2) = init_repo();
        let target_dir = tempfile::TempDir::new().unwrap();
        std::fs::set_permissions(target_dir.path(), std::fs::Permissions::from_mode(0o700))
            .unwrap();
        let sock_dir2 = daemon_dir(&repo2).unwrap();
        std::fs::create_dir_all(sock_dir2.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(target_dir.path(), &sock_dir2).unwrap();
        let err2 =
            validate_socket_dir(&sock_dir2).expect_err("symlinked socket dir must be rejected");
        assert!(
            err2.message().contains("symlinked"),
            "unexpected error: {}",
            err2.message()
        );
    }

    #[test]
    fn idle_shutdown_exits_cleanly() {
        let (_dir, repo) = init_repo();
        let (_replay, handle) = spawn_test_daemon(
            &repo,
            Duration::from_millis(250),
            LandQueueConfig::default(),
        )
        .expect("spawn daemon");
        let exit = handle.join().expect("daemon thread joined");
        assert_eq!(exit, exit_code::IDLE);
    }

    #[test]
    fn proposal_land_rpc_journals_and_lands_human_proposal() {
        let (_dir, repo) = init_repo();
        std::fs::write(repo.join("conflict.txt"), "base\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "conflict.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "base conflict file"]);

        let feat_oid = create_branch_with_file(&repo, "feat/prop", "conflict.txt", "theirs\n");
        std::fs::write(repo.join("conflict.txt"), "ours\n").unwrap();
        crate::test_support::git_in(&repo, &["add", "conflict.txt"]);
        crate::test_support::git_in(&repo, &["commit", "-m", "ours change"]);
        let main_tip = git_text(&repo, &["rev-parse", "HEAD"])
            .unwrap()
            .trim()
            .to_string();

        let summary = create_proposal(
            &repo,
            &CreateProposalRequest {
                branch: "main".to_string(),
                tip_oid: main_tip.clone(),
                source_commit_oid: feat_oid.clone(),
                resolver: "human".to_string(),
                requested_by: "tester".to_string(),
                files: vec![ProposedFileInput {
                    path: "conflict.txt".to_string(),
                    mode: "100644".to_string(),
                    bytes: b"resolved-via-ipc\n".to_vec(),
                }],
                expected_old_oid: None,
            },
        )
        .expect("create_proposal");

        let (_replay, handle) =
            spawn_test_daemon(&repo, Duration::from_secs(5), LandQueueConfig::default())
                .expect("spawn daemon");

        // Model-originated proposal without verification must fail closed even over IPC.
        let model_err = land_proposal_via_daemon(
            &repo,
            "mcp",
            &LandProposalRequest {
                proposal_ref: summary.ref_name.clone(),
                target_branch: "main".to_string(),
                candidate_tree_oid: None,
                verified_tree_oid: None,
                origin: Some("model".to_string()),
                held: false,
                verify_in_scratch: false,
                commit_message: None,
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                expected_tip_oid: Some(main_tip.clone()),
            },
        )
        .expect_err("unverified model proposal must fail closed");
        assert!(
            model_err.message().contains("verification"),
            "unexpected error: {}",
            model_err.message()
        );

        // Human-originated resolution lands cleanly and drops the proposal ref.
        let outcome = land_proposal_via_daemon(
            &repo,
            "desktop",
            &LandProposalRequest {
                proposal_ref: summary.ref_name.clone(),
                target_branch: "main".to_string(),
                candidate_tree_oid: None,
                verified_tree_oid: None,
                origin: Some("human".to_string()),
                held: false,
                verify_in_scratch: false,
                commit_message: Some("Land resolved conflict".to_string()),
                expected_proposal_commit_oid: Some(summary.proposal_commit_oid.clone()),
                expected_tip_oid: Some(main_tip),
            },
        )
        .expect("human proposal should land");

        assert!(outcome.proposal_dropped);
        assert_eq!(outcome.target_branch, "main");
        assert_eq!(
            std::fs::read_to_string(repo.join("conflict.txt")).unwrap(),
            "resolved-via-ipc\n"
        );
        assert!(read_proposal_by_ref(&repo, &summary.ref_name)
            .unwrap()
            .is_none());

        let mut client = DaemonClient::connect_or_spawn(&repo, "test").unwrap();
        client.shutdown().unwrap();
        let _ = handle.join();
    }
}
