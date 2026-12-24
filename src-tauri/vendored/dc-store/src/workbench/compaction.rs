//! Bounded retention for the three append-only workbench tables.
//!
//! No schema change: a receipt's age is the `at` of the event it points at, and
//! every rule below is a predicate over existing rows. See "Retention and
//! compaction" in docs/WORKBENCH.md for the policy this implements.

use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use std::time::Duration;

use super::input::Input;
use super::{Error, MAX_INTEGER, Result};

const HOUR: i64 = 3_600;
const DAY: i64 = 86_400;
/// One pass deletes at most this many rows per table unless asked for less.
const DEFAULT_LIMIT: i64 = 10_000;
const MAX_LIMIT: i64 = 100_000;
/// How long a truncating checkpoint waits for a reader. A longer wait is the
/// connection's own busy timeout, which is for writers, not for this receipt.
const CHECKPOINT_WAIT: Duration = Duration::from_millis(250);
/// Launch claims return `claim_consumed` on replay, which is only safe while
/// the receipt exists. They are never pruned.
const CLAIMS: &str = "('runs.claim','notifications.claim','decisions.claim')";
/// Runs that can still change or spawn work; every revision of one is kept.
const LIVE_RUN: &str = "('prepared','starting','running','unresolved')";
const OPEN_DECISION: &str = "('pending','decided','dispatching')";
const LIVE_QUEUE: &str = "('queued','leased','verifying')";
const ACTIVE_OUTBOX: &str = "('pending','delivering','outcome_unknown','conflict')";

pub(super) fn compact(input: &Input<'_>, now: i64) -> Result<String> {
    input.fields(&[
        "receipt_window_seconds",
        "event_retention_seconds",
        "keep_events",
        "keep_revisions",
        "limit",
    ])?;
    let receipt_window = input.integer("receipt_window_seconds", Some(7 * DAY), MAX_INTEGER)?;
    let event_retention = input.integer("event_retention_seconds", Some(30 * DAY), MAX_INTEGER)?;
    let keep_events = input.integer("keep_events", Some(1_000), MAX_INTEGER)?;
    let keep_revisions = input.integer("keep_revisions", Some(50), MAX_INTEGER)?;
    let limit = input.integer("limit", Some(DEFAULT_LIMIT), MAX_LIMIT)?;
    if receipt_window < HOUR {
        return Err(Error::invalid(
            "receipt_window_seconds must be at least 3600: a retry inside the window must find its receipt",
        ));
    }
    if event_retention < receipt_window {
        return Err(Error::invalid(
            "event_retention_seconds must not be shorter than receipt_window_seconds",
        ));
    }
    if keep_events < 1 || keep_revisions < 1 || limit < 1 {
        return Err(Error::invalid(
            "keep_events, keep_revisions and limit must be at least one",
        ));
    }
    let conn = input.conn;
    // The caller must not already be in a transaction: the deletes commit
    // before the checkpoint, and a checkpoint inside that transaction cannot
    // see the pages it would be reporting.
    if !conn.is_autocommit() {
        return Err(Error::invalid(
            "store.compact checkpoints the WAL and cannot run inside a transaction",
        ));
    }
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let receipt_cutoff = now.saturating_sub(receipt_window);
    let event_cutoff = now.saturating_sub(event_retention);

    // Receipts first: an event is only deletable once no receipt points at it.
    // A receipt whose event is missing is kept (fail closed: its age is unknown).
    let receipt_rule = format!(
        "FROM work_requests r JOIN work_events e ON e.sequence=r.sequence
         WHERE e.at<?1 AND r.method NOT IN {CLAIMS}"
    );
    let receipts_eligible: i64 = conn.query_row(
        &format!("SELECT count(*) {receipt_rule}"),
        [receipt_cutoff],
        |r| r.get(0),
    )?;
    let receipts = conn.execute(
        &format!(
            "DELETE FROM work_requests WHERE id IN (SELECT r.id {receipt_rule} ORDER BY r.sequence LIMIT ?2)"
        ),
        params![receipt_cutoff, limit],
    )? as i64;

    // Events: old, not among the newest `keep_events`, not a receipt's event and
    // not an attention row's source (a foreign key).
    let event_rule = "FROM work_events e
         WHERE e.at<?1
           AND e.sequence<=(SELECT coalesce(max(sequence),0) FROM work_events)-?2
           AND NOT EXISTS(SELECT 1 FROM work_requests r WHERE r.sequence=e.sequence)
           AND NOT EXISTS(SELECT 1 FROM work_attention a WHERE a.source_sequence=e.sequence)";
    let events_eligible: i64 = conn.query_row(
        &format!("SELECT count(*) {event_rule}"),
        params![event_cutoff, keep_events],
        |r| r.get(0),
    )?;
    let events = conn.execute(
        &format!("DELETE FROM work_events WHERE sequence IN (SELECT e.sequence {event_rule} ORDER BY e.sequence LIMIT ?3)"),
        params![event_cutoff, keep_events, limit],
    )? as i64;

    // Revisions: keep the newest `keep_revisions` of every record (the newest is
    // the live row an expected_revision is checked against) and all of an open
    // decision's or live run's history.
    let revision_rule = format!(
        "FROM work_revisions v
         WHERE v.revision<=(SELECT max(x.revision) FROM work_revisions x
                             WHERE x.entity_type=v.entity_type AND x.entity_id=v.entity_id)-?1
           AND NOT EXISTS(SELECT 1 FROM work_decisions d WHERE v.entity_type='decision'
                             AND d.id=v.entity_id AND d.state IN {OPEN_DECISION})
           AND NOT EXISTS(SELECT 1 FROM work_runs u WHERE v.entity_type='run'
                             AND u.id=v.entity_id AND u.state IN {LIVE_RUN})
           AND NOT EXISTS(SELECT 1 FROM work_queue q WHERE v.entity_type='queue'
                             AND q.id=v.entity_id AND q.state IN {LIVE_QUEUE})
           AND NOT EXISTS(SELECT 1 FROM work_outbox o WHERE v.entity_type='outbox'
                             AND o.id=v.entity_id AND o.state IN {ACTIVE_OUTBOX})
           AND NOT EXISTS(SELECT 1 FROM work_issue_sync s WHERE v.entity_type='issue_sync'
                             AND s.id=v.entity_id AND json_type(s.body,'$.pending_proposal') IS NOT NULL)"
    );
    let revisions_eligible: i64 = conn.query_row(
        &format!("SELECT count(*) {revision_rule}"),
        [keep_revisions],
        |r| r.get(0),
    )?;
    let revisions = conn.execute(
        &format!(
            "DELETE FROM work_revisions WHERE rowid IN (SELECT v.rowid {revision_rule} LIMIT ?2)"
        ),
        params![keep_revisions, limit],
    )? as i64;
    tx.commit()?;

    // The freelist above is not read here. Until a checkpoint copies the WAL
    // back into the main file, that count includes pages the WAL still holds,
    // and incremental_vacuum's truncation waits for the same checkpoint.
    let vacuum = reclaim(conn, limit)?;

    Ok(conn.query_row(
        "SELECT json_object('ok',json('true'),
            'item',json_object('id','compaction','revision',1,
              'receipts',json_object('deleted',?1,'eligible',?2,'truncated',json(CASE WHEN ?2>?1 THEN 'true' ELSE 'false' END)),
              'events',json_object('deleted',?3,'eligible',?4,'truncated',json(CASE WHEN ?4>?3 THEN 'true' ELSE 'false' END)),
              'revisions',json_object('deleted',?5,'eligible',?6,'truncated',json(CASE WHEN ?6>?5 THEN 'true' ELSE 'false' END)),
              'vacuum',json_object('incremental',json(CASE WHEN ?7 THEN 'true' ELSE 'false' END),'free_pages_before',?8,'free_pages_after',?9,'checkpoint',?10)),
            'sequence',(SELECT coalesce(max(sequence),0) FROM work_events))",
        params![
            receipts,
            receipts_eligible,
            events,
            events_eligible,
            revisions,
            revisions_eligible,
            vacuum.incremental,
            vacuum.free_before,
            vacuum.free_after,
            vacuum.checkpoint,
        ],
        |r| r.get(0),
    )?)
}

struct VacuumReport {
    incremental: bool,
    free_before: i64,
    free_after: i64,
    checkpoint: &'static str,
}

pub(super) struct Checkpoint {
    busy: i64,
    log: i64,
    checkpointed: i64,
}

impl Checkpoint {
    /// Every frame was copied and the checkpoint was not blocked. `busy != 0`
    /// means a reader stopped the reset, so the WAL can still hold the pages.
    pub(super) fn cleared(&self) -> bool {
        self.busy == 0 && self.checkpointed == self.log
    }
}

/// Checkpoint, then measure the freelist the main file actually holds.
///
/// A WAL database reports `incremental: false` and the on-disk header freelist
/// (the same value before and after) when the checkpoint is blocked. That
/// header does not include frames the WAL still holds. An in-memory or DELETE
/// database has no WAL, so the pragma counts are the file.
fn reclaim(conn: &Connection, limit: i64) -> Result<VacuumReport> {
    let journal: String = conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))?;
    let wal = journal.eq_ignore_ascii_case("wal");
    if wal {
        let copied = checkpoint_wal(conn)?;
        if !copied.cleared() {
            let on_disk = main_file_freelist(conn)?;
            return Ok(VacuumReport {
                incremental: false,
                free_before: on_disk,
                free_after: on_disk,
                checkpoint: "blocked",
            });
        }
    }

    let mode: i64 = conn.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
    let free_before: i64 = conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
    if mode == 2 && free_before > 0 {
        // The pragma frees one page per step; draining its rows runs it out.
        // `limit` is a validated integer, not caller text.
        let mut vacuum = conn.prepare(&format!("PRAGMA incremental_vacuum({limit})"))?;
        let mut rows = vacuum.query([])?;
        while rows.next()?.is_some() {}
    }
    if wal {
        let copied = checkpoint_wal(conn)?;
        if !copied.cleared() {
            let on_disk = main_file_freelist(conn)?;
            return Ok(VacuumReport {
                incremental: false,
                free_before: on_disk,
                free_after: on_disk,
                checkpoint: "blocked",
            });
        }
    }
    let free_after: i64 = conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
    Ok(VacuumReport {
        incremental: mode == 2,
        free_before,
        free_after,
        checkpoint: if wal { "cleared" } else { "not_wal" },
    })
}

pub(super) fn checkpoint_wal(conn: &Connection) -> Result<Checkpoint> {
    let previous: i64 = conn.query_row("PRAGMA busy_timeout", [], |row| row.get(0))?;
    let previous_ms = u64::try_from(previous)
        .map_err(|_| Error::invalid("SQLite returned a negative busy_timeout"))?;
    conn.busy_timeout(CHECKPOINT_WAIT)?;
    let attempt = (|| -> Result<Checkpoint> {
        let truncate = read_checkpoint(conn, "PRAGMA wal_checkpoint(TRUNCATE)")?;
        if truncate.cleared() {
            return Ok(truncate);
        }
        read_checkpoint(conn, "PRAGMA wal_checkpoint(PASSIVE)")
    })();
    let restored = conn.busy_timeout(Duration::from_millis(previous_ms));
    match (attempt, restored) {
        (Err(error), _) => Err(error),
        (Ok(_), Err(error)) => Err(error.into()),
        (Ok(checkpoint), Ok(())) => Ok(checkpoint),
    }
}

fn read_checkpoint(conn: &Connection, pragma: &str) -> Result<Checkpoint> {
    match conn.query_row(pragma, [], |row| {
        Ok(Checkpoint {
            busy: row.get(0)?,
            log: row.get(1)?,
            checkpointed: row.get(2)?,
        })
    }) {
        Ok(checkpoint) => Ok(checkpoint),
        Err(error) if checkpoint_blocked(&error) => Ok(Checkpoint {
            busy: 1,
            log: 0,
            checkpointed: 0,
        }),
        Err(error) => Err(error.into()),
    }
}

fn checkpoint_blocked(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked,
                ..
            },
            _
        )
    )
}

/// The freelist count in the main database header, byte offset 36.
///
/// SQLite updates this when a checkpoint copies page 1 back. The connection's
/// `freelist_count` pragma also sees uncheckpointed WAL frames, which is the
/// count this receipt must not publish.
fn main_file_freelist(conn: &Connection) -> Result<i64> {
    let path: String = conn.query_row(
        "SELECT file FROM pragma_database_list WHERE name='main'",
        [],
        |row| row.get(0),
    )?;
    if path.is_empty() {
        return Err(Error::invalid(
            "WAL checkpoint has no main database file to read",
        ));
    }
    header_freelist(std::path::Path::new(&path))
}

/// Reads the freelist count from the first 40 bytes of the database file at
/// `path`. Only the header is read: this runs whenever a checkpoint is blocked,
/// which is when the profile is busiest, and the file it is asked about can be
/// several gigabytes.
fn header_freelist(path: &std::path::Path) -> Result<i64> {
    let mut header = [0u8; 40];
    open_kept(path)
        .and_then(|file| read_start(&file, &mut header))
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::UnexpectedEof {
                Error::invalid("main database header is shorter than 40 bytes")
            } else {
                Error::invalid(format!("reading the main database header failed: {error}"))
            }
        })?;
    let mut raw = [0u8; 4];
    raw.copy_from_slice(&header[36..40]);
    Ok(i64::from(u32::from_be_bytes(raw)))
}

/// A descriptor of the database at `path` that is never closed.
///
/// POSIX locks belong to the process and the file: closing any descriptor of the
/// database would drop the locks of every connection this process has on it, and
/// another process could then remove the WAL those connections are still using.
/// So each database is opened here once and held until the process ends. The key
/// is the file, not its name: a database replaced at the same path is opened
/// afresh, and one that is held cannot have its identity reused.
#[cfg(unix)]
fn open_kept(path: &std::path::Path) -> std::io::Result<std::sync::Arc<std::fs::File>> {
    use std::os::unix::fs::MetadataExt;
    use std::sync::{Arc, Mutex, PoisonError};
    /// A process works with a handful of profiles. Past this the count is
    /// refused, as it is for a file that cannot be read.
    const MAX_KEPT: usize = 64;
    type Kept = Vec<((u64, u64), Arc<std::fs::File>)>;
    static KEPT: Mutex<Kept> = Mutex::new(Vec::new());

    let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    let meta = std::fs::metadata(path)?;
    let wanted = (meta.dev(), meta.ino());
    if let Some((_, file)) = kept.iter().find(|(key, _)| *key == wanted) {
        return Ok(Arc::clone(file));
    }
    if kept.len() >= MAX_KEPT {
        return Err(std::io::Error::other(format!(
            "this process already holds {MAX_KEPT} databases open to read their headers"
        )));
    }
    let file = Arc::new(std::fs::File::open(path)?);
    // The name may have moved to another file since it was asked about. Whichever
    // file was opened is kept: from here on, no path may close it.
    let key = file
        .metadata()
        .map_or(wanted, |meta| (meta.dev(), meta.ino()));
    kept.push((key, Arc::clone(&file)));
    Ok(file)
}

/// Windows locks belong to the handle that took them, so closing this one
/// releases nothing.
#[cfg(not(unix))]
fn open_kept(path: &std::path::Path) -> std::io::Result<std::sync::Arc<std::fs::File>> {
    std::fs::File::open(path).map(std::sync::Arc::new)
}

/// Positioned, because the kept descriptor is shared.
#[cfg(unix)]
fn read_start(file: &std::fs::File, buf: &mut [u8]) -> std::io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buf, 0)
}

#[cfg(not(unix))]
fn read_start(mut file: &std::fs::File, buf: &mut [u8]) -> std::io::Result<()> {
    std::io::Read::read_exact(&mut file, buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("dc-store-header-{}-{name}", std::process::id()))
    }

    fn header_with_freelist(freelist: u32) -> Vec<u8> {
        let mut header = vec![0u8; 100];
        header[36..40].copy_from_slice(&freelist.to_be_bytes());
        header
    }

    #[test]
    fn the_freelist_is_read_from_the_header() {
        let path = scratch("small");
        std::fs::write(&path, header_with_freelist(827_504)).unwrap();
        assert_eq!(header_freelist(&path).unwrap(), 827_504);
        std::fs::write(&path, &header_with_freelist(1)[..39]).unwrap();
        let error = header_freelist(&path).unwrap_err();
        assert!(error.message.contains("shorter than 40 bytes"), "{error}");
        let _ = std::fs::remove_file(&path);
        assert!(header_freelist(&path).is_err());
    }

    /// The file is a sparse terabyte: any read of the whole file would need a
    /// terabyte of memory, so this finishes only if just the header is read.
    #[cfg(unix)]
    #[test]
    fn a_huge_profile_costs_one_header_read() {
        let path = scratch("sparse");
        let file = std::fs::File::create(&path).unwrap();
        std::io::Write::write_all(&mut &file, &header_with_freelist(42)).unwrap();
        file.set_len(1 << 40).unwrap();
        let answer = header_freelist(&path);
        let _ = std::fs::remove_file(&path);
        assert_eq!(answer.unwrap(), 42);
    }

    #[cfg(unix)]
    const PROBE_DB: &str = "DC_STORE_LOCK_PROBE_DB";

    /// The child half of the lock test below: a process never conflicts with
    /// its own locks, so another one has to ask. Ignored, so it is never run as
    /// a test of its own.
    #[cfg(unix)]
    #[test]
    #[ignore = "child process for the lock test in this module"]
    fn probe_process() {
        let Some(db) = std::env::var_os(PROBE_DB) else {
            return;
        };
        let refused = |sql: &str| {
            let conn = Connection::open(&db).unwrap();
            conn.busy_timeout(Duration::ZERO).unwrap();
            conn.execute_batch(sql).is_err()
        };
        let writer = refused("BEGIN IMMEDIATE;");
        // Exclusive locking before the first read keeps the WAL index in heap
        // memory, so `-shm` is never consulted: only the SHARED lock on the
        // database itself can refuse this.
        let exclusive =
            refused("PRAGMA locking_mode=EXCLUSIVE; SELECT count(*) FROM sqlite_master;");
        println!("PROBE writer_refused={writer} exclusive_refused={exclusive}");
    }

    #[cfg(unix)]
    fn seen_by_another_process(db: &std::path::Path) -> String {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "workbench::compaction::tests::probe_process",
                "--ignored",
                "--nocapture",
            ])
            .env(PROBE_DB, db)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        stdout
            .split("PROBE ")
            .nth(1)
            .and_then(|rest| rest.lines().next())
            .unwrap_or_else(|| {
                panic!(
                    "the probe printed nothing: {stdout} {}",
                    String::from_utf8_lossy(&output.stderr)
                )
            })
            .to_string()
    }

    /// Closing any descriptor of a file drops every POSIX lock the process has
    /// on it. The header is read exactly when a checkpoint is blocked, so when
    /// other connections, often of this process, are using the database.
    #[cfg(unix)]
    #[test]
    fn reading_the_header_keeps_the_locks_of_a_live_connection() {
        const HELD: &str = "writer_refused=true exclusive_refused=true";
        let dir = scratch("locks");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("state.sqlite");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; CREATE TABLE t(x); INSERT INTO t VALUES(1);
             BEGIN IMMEDIATE; INSERT INTO t VALUES(2);",
        )
        .unwrap();
        assert_eq!(seen_by_another_process(&db), HELD, "before the read");
        for _ in 0..2 {
            main_file_freelist(&conn).unwrap();
        }
        assert_eq!(seen_by_another_process(&db), HELD, "after the read");
        conn.execute_batch("COMMIT").unwrap();
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A database that was replaced at the same path is a different file, and
    /// the count published for it must be its own.
    #[test]
    fn a_replaced_file_is_read_afresh() {
        let (path, next) = (scratch("replaced"), scratch("replacement"));
        std::fs::write(&path, header_with_freelist(7)).unwrap();
        assert_eq!(header_freelist(&path).unwrap(), 7);
        std::fs::write(&next, header_with_freelist(9)).unwrap();
        std::fs::rename(&next, &path).unwrap();
        assert_eq!(header_freelist(&path).unwrap(), 9);
        let _ = std::fs::remove_file(&path);
    }
}
