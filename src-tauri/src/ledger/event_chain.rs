//! Append-only `event_chain` sidecar hash chain and atomic SQLite SIEM sink
//! delivery cursors (`siem_sink_cursors`).
//!
//! Why a sidecar table instead of altering `events`:
//! - Existing SQLite queries on `events` stay untouched.
//! - Legacy rows written before `event_chain` existed need no rewrite.
//! - Every new `ledger::insert` writes both `events` and `event_chain` inside
//!   the same SQLite write transaction, so any post-write column tamper on a
//!   chained row is detected deterministically by [`verify_event_chain`].

use super::{
    event_from_row, open_readonly, open_readonly_initialised, with_conn, write_tx, LedgerError,
    LedgerEvent,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Sentinel `prev_sha256` for the first row (`chain_seq == 1`) in `event_chain`.
pub const ZERO_CHAIN_SHA256: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

const EVENT_CHAIN_DOMAIN: &[u8] = b"waylode-event-chain/v1\0";

/// One sidecar hash-chain row linked 1:1 with `events.id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventChainEntry {
    pub event_id: i64,
    pub chain_seq: i64,
    pub prev_sha256: String,
    pub row_sha256: String,
}

/// An event paired with its sidecar chain proof when present.
#[derive(Debug, Clone, PartialEq)]
pub struct ChainedLedgerEvent {
    pub event: LedgerEvent,
    pub chain: Option<EventChainEntry>,
}

/// Details of the first detected hash-chain integrity failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainVerificationError {
    pub chain_seq: i64,
    pub event_id: i64,
    pub reason: String,
}

/// Summary of verifying `.devcouncil/ledger.sqlite` against `event_chain`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainVerificationReport {
    pub valid: bool,
    pub verified_rows: usize,
    pub legacy_unchained_rows: usize,
    pub head_seq: i64,
    pub head_sha256: String,
    pub mismatch: Option<ChainVerificationError>,
}

/// Persisted per-sink SIEM delivery cursor stored atomically inside SQLite.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiemSinkCursor {
    pub sink_id: String,
    pub sink_kind: String,
    pub format: String,
    pub last_event_id: i64,
    pub last_chain_seq: i64,
    pub last_row_sha256: String,
    pub delivered_count: i64,
    pub last_delivered_at: Option<String>,
    pub last_error: Option<String>,
    pub health: String,
}

pub(super) struct ChainableRow<'a> {
    pub id: i64,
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

fn feed_str(h: &mut Sha256, value: &str) {
    let bytes = value.as_bytes();
    h.update((bytes.len() as u64).to_be_bytes());
    h.update(bytes);
}

fn feed_opt_str(h: &mut Sha256, value: Option<&str>) {
    match value {
        Some(v) => {
            h.update([1u8]);
            feed_str(h, v);
        }
        None => h.update([0u8]),
    }
}

fn feed_opt_i64(h: &mut Sha256, value: Option<i64>) {
    match value {
        Some(v) => {
            h.update([1u8]);
            h.update(v.to_be_bytes());
        }
        None => h.update([0u8]),
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Computes the deterministic SHA-256 digest over a row's chain link and every
/// column in `events` using length-prefixed canonical framing.
pub(super) fn compute_row_sha256(
    chain_seq: i64,
    prev_sha256: &str,
    row: &ChainableRow<'_>,
) -> String {
    let mut h = Sha256::new();
    h.update(EVENT_CHAIN_DOMAIN);
    h.update(chain_seq.to_be_bytes());
    feed_str(&mut h, prev_sha256);
    h.update(row.id.to_be_bytes());
    feed_str(&mut h, row.ulid);
    feed_str(&mut h, row.ts_utc);
    h.update(row.schema_version.to_be_bytes());
    feed_str(&mut h, row.repo_path);
    feed_opt_str(&mut h, row.worktree_path);
    feed_str(&mut h, row.actor_kind);
    feed_opt_str(&mut h, row.actor_id);
    feed_opt_str(&mut h, row.session_id);
    feed_opt_str(&mut h, row.task_id);
    feed_str(&mut h, row.action);
    feed_opt_str(&mut h, row.object);
    feed_opt_str(&mut h, row.argv_json);
    feed_str(&mut h, row.outcome);
    feed_opt_str(&mut h, row.verdict_json);
    feed_opt_str(&mut h, row.before_ref);
    feed_opt_str(&mut h, row.after_ref);
    feed_opt_i64(&mut h, row.duration_ms);
    feed_opt_str(&mut h, row.detail_json);
    feed_opt_str(&mut h, row.occurred_at);
    feed_opt_i64(&mut h, row.reflog_ordinal);
    hex_encode(&h.finalize())
}

/// Appends the sidecar `event_chain` row inside the caller's active write
/// transaction immediately after inserting into `events`.
pub(super) fn append_chain_entry_in_tx(
    conn: &Connection,
    row: &ChainableRow<'_>,
) -> Result<EventChainEntry, LedgerError> {
    let prev: Option<(i64, String)> = conn
        .query_row(
            "SELECT chain_seq, row_sha256 FROM event_chain ORDER BY chain_seq DESC LIMIT 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(|e| LedgerError::new("chain_read_failed", e.to_string()))?;

    let (prev_seq, prev_sha256) = prev.unwrap_or_else(|| (0, ZERO_CHAIN_SHA256.to_string()));
    let chain_seq = prev_seq + 1;
    let row_sha256 = compute_row_sha256(chain_seq, &prev_sha256, row);

    conn.execute(
        "INSERT INTO event_chain (event_id, chain_seq, prev_sha256, row_sha256)
         VALUES (?1, ?2, ?3, ?4)",
        params![row.id, chain_seq, prev_sha256, row_sha256],
    )
    .map_err(|e| LedgerError::new("chain_insert_failed", e.to_string()))?;

    Ok(EventChainEntry {
        event_id: row.id,
        chain_seq,
        prev_sha256,
        row_sha256,
    })
}

/// Verifies every row recorded in `event_chain` against the live `events` table
/// on an open connection. Legacy rows without an `event_chain` entry are
/// counted as `legacy_unchained_rows` and do not fail validation.
pub fn verify_event_chain_conn(conn: &Connection) -> Result<ChainVerificationReport, LedgerError> {
    let failed = |e: rusqlite::Error| LedgerError::new("chain_verify_failed", e.to_string());

    let has_chain: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'event_chain')",
            [],
            |r| r.get(0),
        )
        .map_err(failed)?;
    if !has_chain {
        let total_events: i64 = conn
            .query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))
            .map_err(failed)?;
        return Ok(ChainVerificationReport {
            valid: true,
            verified_rows: 0,
            legacy_unchained_rows: usize::try_from(total_events).unwrap_or(0),
            head_seq: 0,
            head_sha256: ZERO_CHAIN_SHA256.to_string(),
            mismatch: None,
        });
    }

    let legacy_unchained: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM events e
             LEFT JOIN event_chain c ON c.event_id = e.id
             WHERE c.event_id IS NULL",
            [],
            |r| r.get(0),
        )
        .map_err(failed)?;

    let mut stmt = conn
        .prepare(
            "SELECT c.event_id, c.chain_seq, c.prev_sha256, c.row_sha256,
                    e.id, e.ulid, e.ts_utc, e.schema_version, e.repo_path, e.worktree_path,
                    e.actor_kind, e.actor_id, e.session_id, e.task_id, e.action, e.object,
                    e.argv_json, e.outcome, e.verdict_json, e.before_ref, e.after_ref,
                    e.duration_ms, e.detail_json, e.occurred_at, e.reflog_ordinal
             FROM event_chain c
             LEFT JOIN events e ON e.id = c.event_id
             ORDER BY c.chain_seq ASC",
        )
        .map_err(failed)?;

    let mut rows = stmt.query([]).map_err(failed)?;
    let mut expected_seq = 1i64;
    let mut expected_prev = ZERO_CHAIN_SHA256.to_string();
    let mut verified_rows = 0usize;
    let mut head_seq = 0i64;
    let mut head_sha256 = ZERO_CHAIN_SHA256.to_string();

    while let Some(r) = rows.next().map_err(failed)? {
        let event_id: i64 = r.get(0).map_err(failed)?;
        let chain_seq: i64 = r.get(1).map_err(failed)?;
        let prev_sha256: String = r.get(2).map_err(failed)?;
        let stored_sha256: String = r.get(3).map_err(failed)?;

        if chain_seq != expected_seq {
            return Ok(ChainVerificationReport {
                valid: false,
                verified_rows,
                legacy_unchained_rows: usize::try_from(legacy_unchained).unwrap_or(0),
                head_seq,
                head_sha256,
                mismatch: Some(ChainVerificationError {
                    chain_seq,
                    event_id,
                    reason: format!(
                        "chain sequence gap: expected chain_seq {expected_seq}, found {chain_seq}"
                    ),
                }),
            });
        }

        if prev_sha256 != expected_prev {
            return Ok(ChainVerificationReport {
                valid: false,
                verified_rows,
                legacy_unchained_rows: usize::try_from(legacy_unchained).unwrap_or(0),
                head_seq,
                head_sha256,
                mismatch: Some(ChainVerificationError {
                    chain_seq,
                    event_id,
                    reason: format!(
                        "prev_sha256 mismatch at chain_seq {chain_seq}: expected {expected_prev}, found {prev_sha256}"
                    ),
                }),
            });
        }

        let joined_id: Option<i64> = r.get(4).map_err(failed)?;
        let Some(id) = joined_id else {
            return Ok(ChainVerificationReport {
                valid: false,
                verified_rows,
                legacy_unchained_rows: usize::try_from(legacy_unchained).unwrap_or(0),
                head_seq,
                head_sha256,
                mismatch: Some(ChainVerificationError {
                    chain_seq,
                    event_id,
                    reason: format!(
                        "chained event row {event_id} is missing from events table (deleted or tampered)"
                    ),
                }),
            });
        };

        let ulid: String = r.get(5).map_err(failed)?;
        let ts_utc: String = r.get(6).map_err(failed)?;
        let schema_version: i64 = r.get(7).map_err(failed)?;
        let repo_path: String = r.get(8).map_err(failed)?;
        let worktree_path: Option<String> = r.get(9).map_err(failed)?;
        let actor_kind: String = r.get(10).map_err(failed)?;
        let actor_id: Option<String> = r.get(11).map_err(failed)?;
        let session_id: Option<String> = r.get(12).map_err(failed)?;
        let task_id: Option<String> = r.get(13).map_err(failed)?;
        let action: String = r.get(14).map_err(failed)?;
        let object: Option<String> = r.get(15).map_err(failed)?;
        let argv_json: Option<String> = r.get(16).map_err(failed)?;
        let outcome: String = r.get(17).map_err(failed)?;
        let verdict_json: Option<String> = r.get(18).map_err(failed)?;
        let before_ref: Option<String> = r.get(19).map_err(failed)?;
        let after_ref: Option<String> = r.get(20).map_err(failed)?;
        let duration_ms: Option<i64> = r.get(21).map_err(failed)?;
        let detail_json: Option<String> = r.get(22).map_err(failed)?;
        let occurred_at: Option<String> = r.get(23).map_err(failed)?;
        let reflog_ordinal: Option<i64> = r.get(24).map_err(failed)?;

        let recomputed = compute_row_sha256(
            chain_seq,
            &prev_sha256,
            &ChainableRow {
                id,
                ulid: &ulid,
                ts_utc: &ts_utc,
                schema_version,
                repo_path: &repo_path,
                worktree_path: worktree_path.as_deref(),
                actor_kind: &actor_kind,
                actor_id: actor_id.as_deref(),
                session_id: session_id.as_deref(),
                task_id: task_id.as_deref(),
                action: &action,
                object: object.as_deref(),
                argv_json: argv_json.as_deref(),
                outcome: &outcome,
                verdict_json: verdict_json.as_deref(),
                before_ref: before_ref.as_deref(),
                after_ref: after_ref.as_deref(),
                duration_ms,
                detail_json: detail_json.as_deref(),
                occurred_at: occurred_at.as_deref(),
                reflog_ordinal,
            },
        );

        if recomputed != stored_sha256 {
            return Ok(ChainVerificationReport {
                valid: false,
                verified_rows,
                legacy_unchained_rows: usize::try_from(legacy_unchained).unwrap_or(0),
                head_seq,
                head_sha256,
                mismatch: Some(ChainVerificationError {
                    chain_seq,
                    event_id,
                    reason: format!(
                        "row_sha256 hash mismatch at event_id {event_id} (chain_seq {chain_seq}): expected {stored_sha256}, computed {recomputed}"
                    ),
                }),
            });
        }

        verified_rows += 1;
        head_seq = chain_seq;
        head_sha256 = stored_sha256.clone();
        expected_prev = stored_sha256;
        expected_seq += 1;
    }

    Ok(ChainVerificationReport {
        valid: true,
        verified_rows,
        legacy_unchained_rows: usize::try_from(legacy_unchained).unwrap_or(0),
        head_seq,
        head_sha256,
        mismatch: None,
    })
}

/// Verifies `.devcouncil/ledger.sqlite` for `repo_path` read-only.
pub fn verify_event_chain(repo_path: &str) -> Result<ChainVerificationReport, LedgerError> {
    let db_path = super::ledger_path(repo_path);
    let conn = open_readonly_initialised(&db_path)?;
    verify_event_chain_conn(&conn)
}

/// Reads events strictly after `after_event_id` in ascending `id` order,
/// joined with their sidecar `event_chain` metadata when present.
pub fn query_events_after_id_with_chain(
    repo_path: &str,
    after_event_id: i64,
    limit: usize,
) -> Result<Vec<ChainedLedgerEvent>, LedgerError> {
    let db_path = super::ledger_path(repo_path);
    let Some(conn) = open_readonly(&db_path)? else {
        return Ok(Vec::new());
    };
    let failed = |e: rusqlite::Error| LedgerError::new("query_failed", e.to_string());
    let has_events: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'events')",
            [],
            |r| r.get(0),
        )
        .map_err(failed)?;
    if !has_events {
        return Ok(Vec::new());
    }
    let has_chain: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'event_chain')",
            [],
            |r| r.get(0),
        )
        .map_err(failed)?;

    let sql = if has_chain {
        "SELECT e.id, e.ulid, e.ts_utc, e.schema_version, e.repo_path, e.worktree_path,
                e.actor_kind, e.actor_id, e.session_id, e.task_id, e.action, e.object,
                e.argv_json, e.outcome, e.verdict_json, e.before_ref, e.after_ref,
                e.duration_ms, e.detail_json,
                c.chain_seq, c.prev_sha256, c.row_sha256
         FROM events e
         LEFT JOIN event_chain c ON c.event_id = e.id
         WHERE e.id > ?1
         ORDER BY e.id ASC
         LIMIT ?2"
    } else {
        "SELECT e.id, e.ulid, e.ts_utc, e.schema_version, e.repo_path, e.worktree_path,
                e.actor_kind, e.actor_id, e.session_id, e.task_id, e.action, e.object,
                e.argv_json, e.outcome, e.verdict_json, e.before_ref, e.after_ref,
                e.duration_ms, e.detail_json,
                NULL, NULL, NULL
         FROM events e
         WHERE e.id > ?1
         ORDER BY e.id ASC
         LIMIT ?2"
    };

    let mut stmt = conn.prepare(sql).map_err(failed)?;
    let lim = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
    let rows = stmt
        .query_map(params![after_event_id, lim], |row| {
            let event = event_from_row(row)?;
            let chain_seq: Option<i64> = row.get(19)?;
            let prev_sha256: Option<String> = row.get(20)?;
            let row_sha256: Option<String> = row.get(21)?;
            let chain = match (chain_seq, prev_sha256, row_sha256) {
                (Some(chain_seq), Some(prev_sha256), Some(row_sha256)) => Some(EventChainEntry {
                    event_id: event.id,
                    chain_seq,
                    prev_sha256,
                    row_sha256,
                }),
                _ => None,
            };
            Ok(ChainedLedgerEvent { event, chain })
        })
        .map_err(failed)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(failed)
}

fn cursor_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SiemSinkCursor> {
    Ok(SiemSinkCursor {
        sink_id: row.get(0)?,
        sink_kind: row.get(1)?,
        format: row.get(2)?,
        last_event_id: row.get(3)?,
        last_chain_seq: row.get(4)?,
        last_row_sha256: row.get(5)?,
        delivered_count: row.get(6)?,
        last_delivered_at: row.get(7)?,
        last_error: row.get(8)?,
        health: row.get(9)?,
    })
}

/// Loads one SIEM sink's delivery cursor from SQLite (read-only).
pub fn load_siem_sink_cursor(
    repo_path: &str,
    sink_id: &str,
) -> Result<Option<SiemSinkCursor>, LedgerError> {
    let db_path = super::ledger_path(repo_path);
    let Some(conn) = open_readonly(&db_path)? else {
        return Ok(None);
    };
    let failed = |e: rusqlite::Error| LedgerError::new("cursor_read_failed", e.to_string());
    let has_table: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'siem_sink_cursors')",
            [],
            |r| r.get(0),
        )
        .map_err(failed)?;
    if !has_table {
        return Ok(None);
    }
    conn.query_row(
        "SELECT sink_id, sink_kind, format, last_event_id, last_chain_seq, last_row_sha256,
                delivered_count, last_delivered_at, last_error, health
         FROM siem_sink_cursors WHERE sink_id = ?1",
        params![sink_id],
        cursor_from_row,
    )
    .optional()
    .map_err(failed)
}

/// Lists all persisted SIEM sink cursors from `.devcouncil/ledger.sqlite` read-only.
pub fn list_siem_sink_cursors(repo_path: &str) -> Result<Vec<SiemSinkCursor>, LedgerError> {
    let db_path = super::ledger_path(repo_path);
    let Some(conn) = open_readonly(&db_path)? else {
        return Ok(Vec::new());
    };
    let failed = |e: rusqlite::Error| LedgerError::new("cursor_read_failed", e.to_string());
    let has_table: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'siem_sink_cursors')",
            [],
            |r| r.get(0),
        )
        .map_err(failed)?;
    if !has_table {
        return Ok(Vec::new());
    }
    let mut stmt = conn
        .prepare(
            "SELECT sink_id, sink_kind, format, last_event_id, last_chain_seq, last_row_sha256,
                    delivered_count, last_delivered_at, last_error, health
             FROM siem_sink_cursors ORDER BY sink_id ASC",
        )
        .map_err(failed)?;
    let rows = stmt.query_map([], cursor_from_row).map_err(failed)?;
    rows.collect::<Result<Vec<_>, _>>().map_err(failed)
}

/// Atomically persists a SIEM sink cursor inside `.devcouncil/ledger.sqlite`.
pub fn upsert_siem_sink_cursor(
    repo_path: &str,
    cursor: &SiemSinkCursor,
) -> Result<(), LedgerError> {
    with_conn(repo_path, |conn| {
        let failed = |e: rusqlite::Error| LedgerError::new("cursor_write_failed", e.to_string());
        let tx = write_tx(conn).map_err(failed)?;
        tx.execute(
            "INSERT INTO siem_sink_cursors (
                sink_id, sink_kind, format, last_event_id, last_chain_seq,
                last_row_sha256, delivered_count, last_delivered_at, last_error, health
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(sink_id) DO UPDATE SET
                sink_kind = excluded.sink_kind,
                format = excluded.format,
                last_event_id = excluded.last_event_id,
                last_chain_seq = excluded.last_chain_seq,
                last_row_sha256 = excluded.last_row_sha256,
                delivered_count = excluded.delivered_count,
                last_delivered_at = excluded.last_delivered_at,
                last_error = excluded.last_error,
                health = excluded.health",
            params![
                cursor.sink_id,
                cursor.sink_kind,
                cursor.format,
                cursor.last_event_id,
                cursor.last_chain_seq,
                cursor.last_row_sha256,
                cursor.delivered_count,
                cursor.last_delivered_at,
                cursor.last_error,
                cursor.health,
            ],
        )
        .map_err(failed)?;
        tx.commit().map_err(failed)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::{append, ledger_path, ActorKind, Draft, Outcome};

    #[test]
    fn event_chain_detects_tampered_column_without_breaking_legacy_rows() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path().to_string_lossy().into_owned();

        let id1 = append(Draft {
            repo_path: repo.clone(),
            actor_kind: Some(ActorKind::Human),
            actor_id: Some("alice".into()),
            session_id: Some("sess-1".into()),
            task_id: Some("task-1".into()),
            action: "git.commit".into(),
            object: Some("abc1234".into()),
            outcome: Some(Outcome::Ok),
            before_ref: Some("0000000".into()),
            after_ref: Some("abc1234".into()),
            duration_ms: Some(42),
            ..Default::default()
        })
        .unwrap();
        let id2 = append(Draft {
            repo_path: repo.clone(),
            actor_kind: Some(ActorKind::Agent),
            actor_id: Some("claude".into()),
            action: "agent.exec".into(),
            object: Some("cargo test".into()),
            outcome: Some(Outcome::Ok),
            ..Default::default()
        })
        .unwrap();
        assert!(id2 > id1);

        let clean = verify_event_chain(&repo).unwrap();
        assert!(clean.valid, "fresh chain must validate: {clean:?}");
        assert_eq!(clean.verified_rows, 2);
        assert_eq!(clean.head_seq, 2);
        assert_eq!(clean.legacy_unchained_rows, 0);
        assert!(clean.mismatch.is_none());

        let db = ledger_path(&repo);
        let conn = Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO events (ulid, ts_utc, schema_version, repo_path, actor_kind, action, outcome)
             VALUES ('01LEGACY000000000000000000', '2025-01-01T00:00:00.000Z', 1, ?1, 'system', 'git.init', 'ok')",
            params![repo],
        )
        .unwrap();
        let with_legacy = verify_event_chain(&repo).unwrap();
        assert!(with_legacy.valid);
        assert_eq!(with_legacy.verified_rows, 2);
        assert_eq!(with_legacy.legacy_unchained_rows, 1);

        conn.execute(
            "UPDATE events SET actor_id = 'mallory' WHERE id = ?1",
            params![id1],
        )
        .unwrap();

        let tampered = verify_event_chain(&repo).unwrap();
        assert!(
            !tampered.valid,
            "tampered column must fail chain validation"
        );
        let mismatch = tampered.mismatch.expect("mismatch details");
        assert_eq!(mismatch.event_id, id1);
        assert_eq!(mismatch.chain_seq, 1);
        assert!(
            mismatch.reason.contains("hash mismatch"),
            "unexpected reason: {}",
            mismatch.reason
        );
    }
}
