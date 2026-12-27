//! Per-worktree SQLite delta overlay storage (`delta.sqlite`) for `StackedStore`.
//!
//! Stores uncommitted or diverged file extractions, declared symbols, and
//! intra-worktree edges for a stacked worktree lane without mutating the shared
//! immutable `base.sqlite` snapshot or poisoning any shared CAS (`F4`, `OQ1`,
//! `OQ2`).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use devmap_extract::model::Extraction;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

use crate::seed::sidecar;

const DELTA_SCHEMA_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS delta_files (
    path            TEXT PRIMARY KEY,
    content_hash    TEXT NOT NULL,
    tombstoned      INTEGER NOT NULL CHECK (tombstoned IN (0, 1)),
    extraction_json TEXT,
    updated_at_ms   INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS delta_symbols (
    path           TEXT NOT NULL,
    qualified_name TEXT NOT NULL,
    name           TEXT NOT NULL,
    kind           TEXT NOT NULL,
    span_start     INTEGER NOT NULL,
    span_end       INTEGER NOT NULL,
    is_exported    INTEGER NOT NULL CHECK (is_exported IN (0, 1)),
    content_hash   INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (path, qualified_name),
    FOREIGN KEY (path) REFERENCES delta_files(path) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_delta_symbols_name ON delta_symbols(name);

CREATE TABLE IF NOT EXISTS delta_edges (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    path          TEXT NOT NULL,
    source_symbol TEXT NOT NULL,
    target_symbol TEXT NOT NULL,
    edge_kind     TEXT NOT NULL,
    confidence    INTEGER NOT NULL CHECK (confidence BETWEEN 0 AND 100),
    FOREIGN KEY (path) REFERENCES delta_files(path) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_delta_edges_source ON delta_edges(source_symbol);
CREATE INDEX IF NOT EXISTS idx_delta_edges_target ON delta_edges(target_symbol);

CREATE TABLE IF NOT EXISTS delta_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS delta_file_subsystems (
    path           TEXT PRIMARY KEY,
    subsystem_id   TEXT NOT NULL,
    layer_name     TEXT NOT NULL,
    is_entry_point INTEGER NOT NULL CHECK (is_entry_point IN (0, 1)),
    symbol_count   INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (path) REFERENCES delta_files(path) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS delta_subsystem_edges (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    path             TEXT NOT NULL,
    source_subsystem TEXT NOT NULL,
    target_subsystem TEXT NOT NULL,
    source_file      TEXT NOT NULL,
    target_file      TEXT NOT NULL,
    FOREIGN KEY (path) REFERENCES delta_files(path) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_delta_subsystem_edges_path
    ON delta_subsystem_edges(path);

CREATE TABLE IF NOT EXISTS delta_scoped_attribution_buckets (
    path           TEXT NOT NULL,
    scope_kind     TEXT NOT NULL CHECK (scope_kind IN ('file', 'package', 'lang')),
    scope_id       TEXT NOT NULL,
    callee_name    TEXT NOT NULL,
    sites_json     TEXT NOT NULL,
    overflow_count INTEGER NOT NULL CHECK (overflow_count >= 0),
    PRIMARY KEY (path, scope_kind, scope_id, callee_name),
    FOREIGN KEY (path) REFERENCES delta_files(path) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_delta_scoped_buckets_lookup
    ON delta_scoped_attribution_buckets(scope_kind, scope_id, callee_name);
"#;

const DELTA_ATTRIBUTION_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS delta_scoped_attribution_buckets (
    path           TEXT NOT NULL,
    scope_kind     TEXT NOT NULL CHECK (scope_kind IN ('file', 'package', 'lang')),
    scope_id       TEXT NOT NULL,
    callee_name    TEXT NOT NULL,
    sites_json     TEXT NOT NULL,
    overflow_count INTEGER NOT NULL CHECK (overflow_count >= 0),
    PRIMARY KEY (path, scope_kind, scope_id, callee_name),
    FOREIGN KEY (path) REFERENCES delta_files(path) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_delta_scoped_buckets_lookup
    ON delta_scoped_attribution_buckets(scope_kind, scope_id, callee_name);
"#;

const DELTA_ARCH_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS delta_file_subsystems (
    path           TEXT PRIMARY KEY,
    subsystem_id   TEXT NOT NULL,
    layer_name     TEXT NOT NULL,
    is_entry_point INTEGER NOT NULL CHECK (is_entry_point IN (0, 1)),
    symbol_count   INTEGER NOT NULL DEFAULT 0,
    FOREIGN KEY (path) REFERENCES delta_files(path) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS delta_subsystem_edges (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    path             TEXT NOT NULL,
    source_subsystem TEXT NOT NULL,
    target_subsystem TEXT NOT NULL,
    source_file      TEXT NOT NULL,
    target_file      TEXT NOT NULL,
    FOREIGN KEY (path) REFERENCES delta_files(path) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_delta_subsystem_edges_path
    ON delta_subsystem_edges(path);
"#;

/// The core tables [`DELTA_SCHEMA_DDL`] creates; a read-only open counts them
/// so pre-existing `delta.sqlite` files without `delta_meta` still open.
const DELTA_TABLE_COUNT: i64 = 3;
const EXTRACTION_SCHEMA_VERSION_KEY: &str = "extraction_schema_version";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeltaFileRecord {
    pub path: String,
    pub content_hash: String,
    pub tombstoned: bool,
    pub extraction: Option<Extraction>,
    pub updated_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaSymbolRecord {
    pub path: String,
    pub qualified_name: String,
    pub name: String,
    pub kind: String,
    pub span_start: usize,
    pub span_end: usize,
    pub is_exported: bool,
    pub content_hash: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaEdgeRecord {
    pub path: String,
    pub source_symbol: String,
    pub target_symbol: String,
    pub edge_kind: String,
    pub confidence: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaFileSubsystemRecord {
    pub path: String,
    pub subsystem_id: String,
    pub layer_name: String,
    pub is_entry_point: bool,
    pub symbol_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaSubsystemEdgeRecord {
    pub path: String,
    pub source_subsystem: String,
    pub target_subsystem: String,
    pub source_file: String,
    pub target_file: String,
}

#[derive(Debug, Clone, Default)]
pub struct DeltaArchitectureOverrides {
    pub file_subsystems: Vec<DeltaFileSubsystemRecord>,
    pub subsystem_edges: Vec<DeltaSubsystemEdgeRecord>,
    pub tombstoned_paths: Vec<String>,
    pub dirty_paths: Vec<String>,
}

/// One file-attributed bucket row persisted in `delta_scoped_attribution_buckets`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeltaScopedAttributionBucketRecord {
    pub path: String,
    pub scope_kind: crate::scoped_attribution::AttributionScopeKind,
    pub scope_id: String,
    pub callee_name: String,
    pub sites: Vec<crate::scoped_attribution::ScopedAttributionSite>,
    pub overflow_count: u32,
}

#[derive(Debug, Clone, Default)]
pub struct DeltaSnapshot {
    pub files: Vec<DeltaFileRecord>,
    pub symbols: Vec<DeltaSymbolRecord>,
    pub edges: Vec<DeltaEdgeRecord>,
    pub extraction_schema_version: Option<String>,
}

/// One file-level mutation in a batched [`DeltaStore::apply_batch`] transaction.
#[derive(Debug, Clone)]
pub enum DeltaBatchOp {
    Upsert {
        rel_path: String,
        content_hash: String,
        extraction: Box<Extraction>,
        edges: Vec<DeltaEdgeRecord>,
        updated_at_ms: u64,
    },
    Tombstone {
        rel_path: String,
        tombstone_marker: String,
        updated_at_ms: u64,
    },
    Remove {
        rel_path: String,
    },
}

/// A read or write of the stacked delta store failed with `SQLITE_CORRUPT`.
///
/// Carried as error context, added where the delta's own connection failed, so
/// a caller that sees a corrupt error from a stacked lane knows which of the
/// lane's two SQLite files it came from: this one, or (anything untagged) the
/// shared base snapshot. Attribution by probing afterwards would blame the
/// wrong file whenever the probe happened not to touch the damaged page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeltaDamaged {
    pub path: PathBuf,
}

impl std::fmt::Display for DeltaDamaged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the stacked delta store {} is damaged",
            self.path.display()
        )
    }
}

impl std::error::Error for DeltaDamaged {}

/// How long a read-only delta open or read waits for a lock by default, and so
/// how long every caller that does not pass its own bound can block.
pub const DEFAULT_READ_WAIT: Duration = Duration::from_secs(5);

/// A read of the stacked delta store gave up waiting for another process's lock
/// (`SQLITE_BUSY` / `SQLITE_LOCKED`) inside the caller's wait bound.
///
/// Not damage and not an empty delta: the delta was never looked at. A caller
/// with a deadline (the hook) reports "could not look" rather than a clean or
/// empty answer. Carried as error context, reachable with `downcast_ref`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeltaBusy {
    pub path: PathBuf,
}

impl std::fmt::Display for DeltaBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the stacked delta store {} is busy: another process holds a write lock on it; \
             wait for that writer (often a running `devmap seed --sync-delta`) to finish and retry",
            self.path.display()
        )
    }
}

impl std::error::Error for DeltaBusy {}

fn is_lock_contention(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<rusqlite::Error>(),
            Some(rusqlite::Error::SqliteFailure(e, _))
                if matches!(
                    e.code,
                    rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                )
        )
    })
}

/// Tag `result`'s error with what it says about the delta at `path`: damage
/// ([`DeltaDamaged`]) or lock contention ([`DeltaBusy`]). A busy error is never
/// labelled damage.
fn tag_damage<T>(path: &Path, result: Result<T>) -> Result<T> {
    result.map_err(|error| {
        if crate::Store::is_database_corrupt(&error)
            && error.downcast_ref::<DeltaDamaged>().is_none()
        {
            error.context(DeltaDamaged {
                path: path.to_path_buf(),
            })
        } else if is_lock_contention(&error) && error.downcast_ref::<DeltaBusy>().is_none() {
            error.context(DeltaBusy {
                path: path.to_path_buf(),
            })
        } else {
            error
        }
    })
}

pub struct DeltaStore {
    conn: Mutex<Connection>,
    path: PathBuf,
    write_tx_count: AtomicU64,
    load_snapshot_count: AtomicU64,
}

impl std::fmt::Debug for DeltaStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeltaStore")
            .field("path", &self.path)
            .finish()
    }
}

/// The `-journal`, `-wal` and `-shm` beside `db` that are symlinks.
fn symlinked_sidecars(db: &Path) -> Vec<PathBuf> {
    crate::seed::SQLITE_SIDECARS
        .into_iter()
        .map(|suffix| sidecar(db, suffix))
        .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()))
        .collect()
}

impl DeltaStore {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self> {
        tag_damage(path.as_ref(), Self::open_untagged(path.as_ref()))
    }

    fn open_untagged(path: &Path) -> Result<Self> {
        let path = path.to_path_buf();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("cannot create {}", parent.display()))?;
        }
        let mut conn = Connection::open(&path)
            .with_context(|| format!("cannot open delta store {}", path.display()))?;
        Self::configure(&conn)?;
        // One transaction, so a reader that opens while the file is being
        // created sees either no delta tables or all of them, never some: each
        // statement of the batch would otherwise commit on its own, and a reader
        // between two of them would find `delta_files` but not `delta_edges`.
        // Deferred, so reopening a delta whose schema exists still takes no
        // write lock: every statement is then an `IF NOT EXISTS` no-op.
        let schema = conn
            .transaction_with_behavior(TransactionBehavior::Deferred)
            .and_then(|tx| {
                tx.execute_batch(DELTA_SCHEMA_DDL)?;
                let has_meta: Option<String> = tx
                    .query_row(
                        "SELECT value FROM delta_meta WHERE key = ?1",
                        params![EXTRACTION_SCHEMA_VERSION_KEY],
                        |row| row.get(0),
                    )
                    .optional()?;
                if has_meta.is_none() {
                    let has_rows: bool =
                        tx.query_row("SELECT EXISTS(SELECT 1 FROM delta_files)", [], |row| {
                            row.get(0)
                        })?;
                    if !has_rows {
                        tx.execute(
                            "INSERT OR REPLACE INTO delta_meta (key, value) VALUES (?1, ?2)",
                            params![
                                EXTRACTION_SCHEMA_VERSION_KEY,
                                devmap_extract::cache::EXTRACTION_SCHEMA_VERSION
                            ],
                        )?;
                    }
                }
                tx.commit()
            });
        schema.with_context(|| format!("cannot initialize delta schema at {}", path.display()))?;
        empty_if_outdated(&mut conn)
            .with_context(|| format!("cannot empty the outdated delta {}", path.display()))?;
        Ok(Self {
            conn: Mutex::new(conn),
            path,
            write_tx_count: AtomicU64::new(0),
            load_snapshot_count: AtomicU64::new(0),
        })
    }

    /// Open an existing `delta.sqlite` for reading: no creation, no schema
    /// statements, no journal-mode change. `None` when the file does not exist.
    ///
    /// An ordinary read-only connection, never an immutable one: a live delta is
    /// rewritten by the detached `seed --sync-delta`, and an immutable open takes
    /// no lock, so it could read a torn page or a stale file. The delta is kept
    /// in rollback-journal mode (see `configure`), so this open takes SQLite's
    /// shared lock, creates no `-shm`/`-wal` sidecar and needs no write access
    /// to the state directory. A delta left in WAL mode by an older build cannot
    /// be read without creating those sidecars: in a read-only directory that is
    /// an error naming the reason, never an empty or stale answer.
    pub fn open_read_only<P: AsRef<Path>>(path: P) -> Result<Option<Self>> {
        Self::open_read_only_within(path, DEFAULT_READ_WAIT)
    }

    /// [`open_read_only`](Self::open_read_only) that waits at most `wait` for a
    /// lock, on the open and on every later read through this store (see
    /// [`limit_wait`](Self::limit_wait)). A writer that outlasts it fails with a
    /// [`DeltaBusy`]-tagged error. The delta stays in rollback-journal mode, so a
    /// reader cannot read through a writer's lock: the bound makes the refusal
    /// prompt and typed, not the read possible.
    pub fn open_read_only_within<P: AsRef<Path>>(path: P, wait: Duration) -> Result<Option<Self>> {
        tag_damage(
            path.as_ref(),
            Self::open_read_only_untagged(path.as_ref(), wait),
        )
    }

    /// Bound how long any later statement on this connection waits for a lock.
    /// A caller that spends part of a deadline between statements lowers it to
    /// what is left, so open and reads together stay inside the deadline.
    pub fn limit_wait(&self, wait: Duration) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("delta store mutex poisoned"))?;
        conn.busy_timeout(wait.max(Duration::from_millis(1)))?;
        Ok(())
    }

    fn open_read_only_untagged(path: &Path, wait: Duration) -> Result<Option<Self>> {
        let path = path.to_path_buf();
        if !path.is_file() {
            return Ok(None);
        }
        if let Some(link) = symlinked_sidecars(&path).into_iter().next() {
            bail!(
                "delta store {} cannot be read: {} is a symlink, which SQLite will not follow; \
                 run `devmap seed --sync-delta`, which unlinks it",
                path.display(),
                link.display()
            );
        }
        let conn = Connection::open_with_flags(
            &path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .with_context(|| format!("cannot open delta store {} read-only", path.display()))?;
        conn.execute_batch("PRAGMA trusted_schema = OFF;")?;
        conn.busy_timeout(wait.max(Duration::from_millis(1)))?;
        // SQLite opens lazily: read now, so a refusal is reported here. The read
        // is the delta tables that exist, which also says whether a writer has
        // committed the schema yet.
        let tables = conn
            .prepare(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN \
                 ('delta_files', 'delta_symbols', 'delta_edges')",
            )
            .and_then(|mut statement| statement.query_row([], |row| row.get::<_, i64>(0)))
            .map_err(|err| {
                let code = match &err {
                    rusqlite::Error::SqliteFailure(e, _) => Some(*e),
                    _ => None,
                };
                let why = match code {
                    Some(e) if e.extended_code == rusqlite::ffi::SQLITE_READONLY_ROLLBACK => {
                        "an interrupted writer left a hot rollback journal that a read-only open \
                         cannot roll back; run `devmap seed --sync-delta`"
                    }
                    Some(e)
                        if matches!(
                            e.code,
                            rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked
                        ) =>
                    {
                        "another process holds a write lock on it; wait for that writer (often a \
                         running `devmap seed --sync-delta`) to finish and retry"
                    }
                    Some(e) if e.code == rusqlite::ErrorCode::ReadOnly => {
                        "a WAL-mode delta from an earlier build in a read-only state directory is \
                         unreadable, not empty"
                    }
                    _ => "the database could not be read",
                };
                anyhow::Error::new(err).context(format!(
                    "delta store {} cannot be read ({why})",
                    path.display()
                ))
            })?;
        match tables {
            // A writer has created the file but not yet committed the schema, so
            // nothing has been written to it: that is no delta, as a missing
            // file is, not a store whose first query fails.
            0 => Ok(None),
            DELTA_TABLE_COUNT => Ok(Some(Self {
                conn: Mutex::new(conn),
                path,
                write_tx_count: AtomicU64::new(0),
                load_snapshot_count: AtomicU64::new(0),
            })),
            // The schema is created in one transaction, so only damage or a
            // build older than that leaves part of it.
            found => bail!(
                "delta store {} cannot be read: it has {found} of the {DELTA_TABLE_COUNT} delta \
                 tables, so its schema is incomplete; run `devmap seed --sync-delta`",
                path.display()
            ),
        }
    }

    pub fn open_existing<P: AsRef<Path>>(path: P) -> Result<Option<Self>> {
        let path = path.as_ref();
        if !path.is_file() {
            return Ok(None);
        }
        // SQLite refuses a journal or WAL sidecar that is a symlink, which
        // strands the delta. A real sidecar is never a link: unlink it (the link
        // only, never its target) and say so.
        for link in symlinked_sidecars(path) {
            std::fs::remove_file(&link)
                .with_context(|| format!("cannot unlink the symlinked {}", link.display()))?;
            eprintln!(
                "devmap: unlinked {}, a symlink where SQLite keeps a delta sidecar (its target was not touched)",
                link.display()
            );
        }
        Self::open(path).map(Some)
    }

    fn configure(conn: &Connection) -> Result<()> {
        conn.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA foreign_keys = ON;")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // Leaving WAL needs exclusive access: read the mode back, never assume it.
        let mode: String = conn
            .query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))
            .context("cannot switch the delta store to rollback-journal mode (another connection holds it)")?;
        if !mode.eq_ignore_ascii_case("delete") {
            bail!("delta store stayed in {mode} journal mode: another connection holds it open");
        }
        Ok(())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Number of committed write transactions executed through this handle.
    pub fn write_tx_count(&self) -> u64 {
        self.write_tx_count.load(Ordering::Relaxed)
    }

    /// Number of full [`Self::load_snapshot`] calls executed through this handle.
    pub fn load_snapshot_count(&self) -> u64 {
        self.load_snapshot_count.load(Ordering::Relaxed)
    }

    /// Whether a thread panicked while holding this handle's connection, so
    /// every later call on it fails closed. A cache must not hand it out again.
    pub fn is_poisoned(&self) -> bool {
        self.conn.is_poisoned()
    }

    /// SQLite's `PRAGMA data_version` for this connection.
    ///
    /// Changes whenever another connection commits a write to `delta.sqlite`,
    /// even when file size and mtime remain unchanged.
    pub fn data_version(&self) -> Result<i64> {
        tag_damage(&self.path, self.data_version_untagged())
    }

    fn data_version_untagged(&self) -> Result<i64> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("delta store mutex poisoned"))?;
        conn.query_row("PRAGMA data_version", [], |row| row.get(0))
            .map_err(Into::into)
    }

    /// All file paths currently tracked in `delta_files`, without decoding
    /// `extraction_json`, symbols, or edges.
    pub fn list_paths(&self) -> Result<BTreeSet<String>> {
        tag_damage(&self.path, self.list_paths_untagged())
    }

    fn list_paths_untagged(&self) -> Result<BTreeSet<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("delta store mutex poisoned"))?;
        let mut stmt = conn.prepare("SELECT path FROM delta_files ORDER BY path")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = BTreeSet::new();
        for row in rows {
            out.insert(row?);
        }
        Ok(out)
    }

    /// Apply a batch of upserts, tombstones, and removals in a single SQLite
    /// `IMMEDIATE` write transaction.
    ///
    /// An empty `ops` slice is a no-op and starts no transaction.
    pub fn apply_batch(&self, ops: &[DeltaBatchOp]) -> Result<()> {
        if ops.is_empty() {
            return Ok(());
        }
        tag_damage(&self.path, self.apply_batch_untagged(ops))
    }

    fn apply_batch_untagged(&self, ops: &[DeltaBatchOp]) -> Result<()> {
        enum PreparedOp<'a> {
            Upsert {
                rel_path: &'a str,
                content_hash: &'a str,
                extraction_json: String,
                extraction: &'a Extraction,
                edges: &'a [DeltaEdgeRecord],
                updated_at_ms: u64,
            },
            Tombstone {
                rel_path: &'a str,
                tombstone_marker: &'a str,
                updated_at_ms: u64,
            },
            Remove {
                rel_path: &'a str,
            },
        }

        // Validate and serialize outside the SQLite write lock.
        let mut prepared = Vec::with_capacity(ops.len());
        let mut wrote_extraction = false;
        for op in ops {
            match op {
                DeltaBatchOp::Upsert {
                    rel_path,
                    content_hash,
                    extraction,
                    edges,
                    updated_at_ms,
                } => {
                    if rel_path.is_empty() {
                        bail!("delta file path must not be empty");
                    }
                    let extraction_json = serde_json::to_string(extraction.as_ref())
                        .context("serialize delta Extraction")?;
                    wrote_extraction = true;
                    prepared.push(PreparedOp::Upsert {
                        rel_path: rel_path.as_str(),
                        content_hash: content_hash.as_str(),
                        extraction_json,
                        extraction: extraction.as_ref(),
                        edges: edges.as_slice(),
                        updated_at_ms: *updated_at_ms,
                    });
                }
                DeltaBatchOp::Tombstone {
                    rel_path,
                    tombstone_marker,
                    updated_at_ms,
                } => {
                    if rel_path.is_empty() {
                        bail!("delta file path must not be empty");
                    }
                    prepared.push(PreparedOp::Tombstone {
                        rel_path: rel_path.as_str(),
                        tombstone_marker: tombstone_marker.as_str(),
                        updated_at_ms: *updated_at_ms,
                    });
                }
                DeltaBatchOp::Remove { rel_path } => {
                    prepared.push(PreparedOp::Remove {
                        rel_path: rel_path.as_str(),
                    });
                }
            }
        }

        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("delta store mutex poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if wrote_extraction {
            tx.execute_batch(DELTA_ARCH_DDL)?;
        }
        {
            let mut del_file = tx.prepare("DELETE FROM delta_files WHERE path = ?1")?;
            let mut ins_upsert = tx.prepare(
                "INSERT INTO delta_files (path, content_hash, tombstoned, extraction_json, updated_at_ms)
                 VALUES (?1, ?2, 0, ?3, ?4)",
            )?;
            let mut ins_tombstone = tx.prepare(
                "INSERT INTO delta_files (path, content_hash, tombstoned, extraction_json, updated_at_ms)
                 VALUES (?1, ?2, 1, NULL, ?3)",
            )?;
            let mut ins_symbol = tx.prepare(
                "INSERT OR REPLACE INTO delta_symbols
                    (path, qualified_name, name, kind, span_start, span_end, is_exported, content_hash)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )?;
            let mut ins_edge = tx.prepare(
                "INSERT INTO delta_edges (path, source_symbol, target_symbol, edge_kind, confidence)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
            )?;

            for op in prepared {
                match op {
                    PreparedOp::Upsert {
                        rel_path,
                        content_hash,
                        extraction_json,
                        extraction,
                        edges,
                        updated_at_ms,
                    } => {
                        del_file.execute(params![rel_path])?;
                        ins_upsert.execute(params![
                            rel_path,
                            content_hash,
                            extraction_json,
                            updated_at_ms as i64
                        ])?;
                        for sym in &extraction.symbols {
                            ins_symbol.execute(params![
                                rel_path,
                                sym.qualified_name,
                                sym.name,
                                sym.kind.as_str(),
                                sym.span.start_byte as i64,
                                sym.span.end_byte as i64,
                                sym.is_exported as i32,
                                extraction.content_hash as i64,
                            ])?;
                        }
                        for edge in edges {
                            ins_edge.execute(params![
                                rel_path,
                                edge.source_symbol,
                                edge.target_symbol,
                                edge.edge_kind,
                                i64::from(edge.confidence.min(100)),
                            ])?;
                        }
                        insert_file_architecture(&tx, rel_path, extraction, edges)?;
                    }
                    PreparedOp::Tombstone {
                        rel_path,
                        tombstone_marker,
                        updated_at_ms,
                    } => {
                        del_file.execute(params![rel_path])?;
                        ins_tombstone.execute(params![
                            rel_path,
                            tombstone_marker,
                            updated_at_ms as i64
                        ])?;
                    }
                    PreparedOp::Remove { rel_path } => {
                        del_file.execute(params![rel_path])?;
                    }
                }
            }
        }
        if wrote_extraction {
            tx.execute(
                "CREATE TABLE IF NOT EXISTS delta_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
                [],
            )?;
            tx.execute(
                "INSERT OR REPLACE INTO delta_meta (key, value) VALUES (?1, ?2)",
                params![
                    EXTRACTION_SCHEMA_VERSION_KEY,
                    devmap_extract::cache::EXTRACTION_SCHEMA_VERSION
                ],
            )?;
        }
        tx.commit()?;
        self.write_tx_count.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Total bytes on disk of `delta.sqlite` plus any active `-wal` sidecar.
    pub fn bytes_on_disk(&self) -> u64 {
        let main = std::fs::symlink_metadata(&self.path)
            .map(|m| m.len())
            .unwrap_or(0);
        let wal = std::fs::symlink_metadata(sidecar(&self.path, "-wal"))
            .map(|m| m.len())
            .unwrap_or(0);
        main.saturating_add(wal)
    }

    pub fn extraction_schema_version(&self) -> Result<Option<String>> {
        tag_damage(&self.path, self.extraction_schema_version_untagged())
    }

    fn extraction_schema_version_untagged(&self) -> Result<Option<String>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("delta store mutex poisoned"))?;
        read_extraction_schema_version(&conn)
    }

    pub fn dirty_file_count(&self) -> Result<usize> {
        tag_damage(&self.path, self.dirty_file_count_untagged())
    }

    fn dirty_file_count_untagged(&self) -> Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("delta store mutex poisoned"))?;
        let count: i64 = conn.query_row("SELECT COUNT(*) FROM delta_files", [], |r| r.get(0))?;
        usize::try_from(count).context("negative delta_files count")
    }

    pub fn file_hash(&self, rel_path: &str) -> Result<Option<(String, bool)>> {
        tag_damage(&self.path, self.file_hash_untagged(rel_path))
    }

    fn file_hash_untagged(&self, rel_path: &str) -> Result<Option<(String, bool)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("delta store mutex poisoned"))?;
        conn.query_row(
            "SELECT content_hash, tombstoned FROM delta_files WHERE path = ?1",
            params![rel_path],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? != 0)),
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn upsert_extracted_file(
        &self,
        rel_path: &str,
        content_hash: &str,
        extraction: &Extraction,
        edges: &[DeltaEdgeRecord],
        updated_at_ms: u64,
    ) -> Result<()> {
        tag_damage(
            &self.path,
            self.upsert_extracted_file_untagged(
                rel_path,
                content_hash,
                extraction,
                edges,
                updated_at_ms,
            ),
        )
    }

    fn upsert_extracted_file_untagged(
        &self,
        rel_path: &str,
        content_hash: &str,
        extraction: &Extraction,
        edges: &[DeltaEdgeRecord],
        updated_at_ms: u64,
    ) -> Result<()> {
        if rel_path.is_empty() {
            bail!("delta file path must not be empty");
        }
        let extraction_json =
            serde_json::to_string(extraction).context("serialize delta Extraction")?;
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("delta store mutex poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM delta_files WHERE path = ?1", params![rel_path])?;
        tx.execute(
            "INSERT INTO delta_files (path, content_hash, tombstoned, extraction_json, updated_at_ms)
             VALUES (?1, ?2, 0, ?3, ?4)",
            params![rel_path, content_hash, extraction_json, updated_at_ms as i64],
        )?;
        for sym in &extraction.symbols {
            tx.execute(
                "INSERT OR REPLACE INTO delta_symbols
                    (path, qualified_name, name, kind, span_start, span_end, is_exported, content_hash)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    rel_path,
                    sym.qualified_name,
                    sym.name,
                    sym.kind.as_str(),
                    sym.span.start_byte as i64,
                    sym.span.end_byte as i64,
                    sym.is_exported as i32,
                    extraction.content_hash as i64,
                ],
            )?;
        }
        for edge in edges {
            tx.execute(
                "INSERT INTO delta_edges (path, source_symbol, target_symbol, edge_kind, confidence)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    rel_path,
                    edge.source_symbol,
                    edge.target_symbol,
                    edge.edge_kind,
                    i64::from(edge.confidence.min(100)),
                ],
            )?;
        }
        tx.execute_batch(DELTA_ARCH_DDL)?;
        insert_file_architecture(&tx, rel_path, extraction, edges)?;
        tx.execute(
            "CREATE TABLE IF NOT EXISTS delta_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL)",
            [],
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO delta_meta (key, value) VALUES (?1, ?2)",
            params![
                EXTRACTION_SCHEMA_VERSION_KEY,
                devmap_extract::cache::EXTRACTION_SCHEMA_VERSION
            ],
        )?;
        tx.commit()?;
        self.write_tx_count.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    pub fn tombstone_file(
        &self,
        rel_path: &str,
        tombstone_marker: &str,
        updated_at_ms: u64,
    ) -> Result<()> {
        tag_damage(
            &self.path,
            self.tombstone_file_untagged(rel_path, tombstone_marker, updated_at_ms),
        )
    }

    fn tombstone_file_untagged(
        &self,
        rel_path: &str,
        tombstone_marker: &str,
        updated_at_ms: u64,
    ) -> Result<()> {
        if rel_path.is_empty() {
            bail!("delta file path must not be empty");
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("delta store mutex poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM delta_files WHERE path = ?1", params![rel_path])?;
        tx.execute(
            "INSERT INTO delta_files (path, content_hash, tombstoned, extraction_json, updated_at_ms)
             VALUES (?1, ?2, 1, NULL, ?3)",
            params![rel_path, tombstone_marker, updated_at_ms as i64],
        )?;
        tx.commit()?;
        self.write_tx_count.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    pub fn remove_clean_file(&self, rel_path: &str) -> Result<()> {
        tag_damage(&self.path, self.remove_clean_file_untagged(rel_path))
    }

    fn remove_clean_file_untagged(&self, rel_path: &str) -> Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("delta store mutex poisoned"))?;
        conn.execute("DELETE FROM delta_files WHERE path = ?1", params![rel_path])?;
        self.write_tx_count.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    pub fn load_snapshot(&self) -> Result<DeltaSnapshot> {
        tag_damage(&self.path, self.load_snapshot_untagged())
    }

    fn load_snapshot_untagged(&self) -> Result<DeltaSnapshot> {
        self.load_snapshot_count.fetch_add(1, Ordering::Relaxed);
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("delta store mutex poisoned"))?;
        let files = {
            let mut stmt = conn.prepare(
                "SELECT path, content_hash, tombstoned, extraction_json, updated_at_ms
                 FROM delta_files ORDER BY path",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)? != 0,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, i64>(4)? as u64,
                ))
            })?;
            let mut out = Vec::new();
            for row in rows {
                let (path, content_hash, tombstoned, extraction_json, updated_at_ms) = row?;
                let extraction = match extraction_json {
                    Some(raw) => Some(
                        serde_json::from_str::<Extraction>(&raw)
                            .with_context(|| format!("corrupt delta extraction_json for {path}"))?,
                    ),
                    None => None,
                };
                out.push(DeltaFileRecord {
                    path,
                    content_hash,
                    tombstoned,
                    extraction,
                    updated_at_ms,
                });
            }
            out
        };

        let symbols = {
            let mut stmt = conn.prepare(
                "SELECT path, qualified_name, name, kind, span_start, span_end, is_exported, content_hash
                 FROM delta_symbols ORDER BY path, span_start, qualified_name",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(DeltaSymbolRecord {
                    path: row.get(0)?,
                    qualified_name: row.get(1)?,
                    name: row.get(2)?,
                    kind: row.get(3)?,
                    span_start: usize::try_from(row.get::<_, i64>(4)?.max(0)).unwrap_or(0),
                    span_end: usize::try_from(row.get::<_, i64>(5)?.max(0)).unwrap_or(0),
                    is_exported: row.get::<_, i64>(6)? != 0,
                    content_hash: row.get::<_, i64>(7)? as u64,
                })
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };

        let edges = {
            let mut stmt = conn.prepare(
                "SELECT path, source_symbol, target_symbol, edge_kind, confidence
                 FROM delta_edges ORDER BY id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(DeltaEdgeRecord {
                    path: row.get(0)?,
                    source_symbol: row.get(1)?,
                    target_symbol: row.get(2)?,
                    edge_kind: row.get(3)?,
                    confidence: u8::try_from(row.get::<_, i64>(4)?.clamp(0, 100)).unwrap_or(0),
                })
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };

        let extraction_schema_version = read_extraction_schema_version(&conn)?;

        Ok(DeltaSnapshot {
            files,
            symbols,
            edges,
            extraction_schema_version,
        })
    }

    /// Load incremental architecture overrides from `delta.sqlite`.
    ///
    /// Compatible with older read-only `delta.sqlite` files that predate
    /// `delta_file_subsystems` / `delta_subsystem_edges`: returns empty
    /// architecture vectors when those tables do not exist.
    pub fn load_architecture_overrides(&self) -> Result<DeltaArchitectureOverrides> {
        tag_damage(&self.path, self.load_architecture_overrides_untagged())
    }

    fn load_architecture_overrides_untagged(&self) -> Result<DeltaArchitectureOverrides> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("delta store mutex poisoned"))?;
        let mut tombstoned_paths = Vec::new();
        let mut dirty_paths = Vec::new();
        {
            let mut stmt =
                conn.prepare("SELECT path, tombstoned FROM delta_files ORDER BY path")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)? != 0))
            })?;
            for row in rows {
                let (path, tombstoned) = row?;
                dirty_paths.push(path.clone());
                if tombstoned {
                    tombstoned_paths.push(path);
                }
            }
        }

        let has_file_subsystems: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'delta_file_subsystems'",
            [],
            |row| row.get(0),
        )?;
        let file_subsystems = if has_file_subsystems > 0 {
            let mut stmt = conn.prepare(
                "SELECT path, subsystem_id, layer_name, is_entry_point, symbol_count
                 FROM delta_file_subsystems ORDER BY path",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(DeltaFileSubsystemRecord {
                    path: row.get(0)?,
                    subsystem_id: row.get(1)?,
                    layer_name: row.get(2)?,
                    is_entry_point: row.get::<_, i64>(3)? != 0,
                    symbol_count: u32::try_from(row.get::<_, i64>(4)?.max(0)).unwrap_or(0),
                })
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        } else {
            Vec::new()
        };

        let has_sub_edges: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'delta_subsystem_edges'",
            [],
            |row| row.get(0),
        )?;
        let subsystem_edges = if has_sub_edges > 0 {
            let mut stmt = conn.prepare(
                "SELECT path, source_subsystem, target_subsystem, source_file, target_file
                 FROM delta_subsystem_edges ORDER BY id",
            )?;
            let rows = stmt.query_map([], |row| {
                Ok(DeltaSubsystemEdgeRecord {
                    path: row.get(0)?,
                    source_subsystem: row.get(1)?,
                    target_subsystem: row.get(2)?,
                    source_file: row.get(3)?,
                    target_file: row.get(4)?,
                })
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        } else {
            Vec::new()
        };

        Ok(DeltaArchitectureOverrides {
            file_subsystems,
            subsystem_edges,
            tombstoned_paths,
            dirty_paths,
        })
    }

    /// Read all `References` edges recorded in `delta_edges`.
    pub fn reference_edges(&self) -> Result<Vec<DeltaEdgeRecord>> {
        tag_damage(&self.path, self.reference_edges_untagged())
    }

    fn reference_edges_untagged(&self) -> Result<Vec<DeltaEdgeRecord>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("delta store mutex poisoned"))?;
        let mut stmt = conn.prepare(
            "SELECT path, source_symbol, target_symbol, edge_kind, confidence
             FROM delta_edges
             WHERE edge_kind = 'References'
             ORDER BY id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(DeltaEdgeRecord {
                path: row.get(0)?,
                source_symbol: row.get(1)?,
                target_symbol: row.get(2)?,
                edge_kind: row.get(3)?,
                confidence: u8::try_from(row.get::<_, i64>(4)?.clamp(0, 100)).unwrap_or(0),
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    /// Replace all precomputed scoped attribution buckets contributed by
    /// `rel_path` in `delta.sqlite`. Calling this with an empty slice removes
    /// any previous buckets for `rel_path`.
    pub fn replace_scoped_attribution_buckets(
        &self,
        rel_path: &str,
        buckets: &std::collections::BTreeMap<
            crate::scoped_attribution::ScopedBucketKey,
            crate::scoped_attribution::ScopedAttributionBucket,
        >,
    ) -> Result<()> {
        tag_damage(
            &self.path,
            self.replace_scoped_attribution_buckets_untagged(rel_path, buckets),
        )
    }

    fn replace_scoped_attribution_buckets_untagged(
        &self,
        rel_path: &str,
        buckets: &std::collections::BTreeMap<
            crate::scoped_attribution::ScopedBucketKey,
            crate::scoped_attribution::ScopedAttributionBucket,
        >,
    ) -> Result<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("delta store mutex poisoned"))?;
        conn.execute_batch(DELTA_ATTRIBUTION_DDL)?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "DELETE FROM delta_scoped_attribution_buckets WHERE path = ?1",
            params![rel_path],
        )?;
        if !buckets.is_empty() {
            let mut insert = tx.prepare(
                "INSERT OR REPLACE INTO delta_scoped_attribution_buckets
                 (path, scope_kind, scope_id, callee_name, sites_json, overflow_count)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            for (key, bucket) in buckets {
                let sites_json = serde_json::to_string(&bucket.sites)?;
                insert.execute(params![
                    rel_path,
                    key.scope_kind.as_str(),
                    key.scope_id,
                    key.callee_name,
                    sites_json,
                    i64::from(bucket.overflow_count),
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Load all scoped attribution bucket rows recorded in `delta.sqlite`.
    /// Returns an empty vector on older `delta.sqlite` files that predate
    /// `delta_scoped_attribution_buckets`.
    pub fn load_scoped_attribution_buckets(
        &self,
    ) -> Result<Vec<DeltaScopedAttributionBucketRecord>> {
        tag_damage(&self.path, self.load_scoped_attribution_buckets_untagged())
    }

    fn load_scoped_attribution_buckets_untagged(
        &self,
    ) -> Result<Vec<DeltaScopedAttributionBucketRecord>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("delta store mutex poisoned"))?;
        let has_table: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'delta_scoped_attribution_buckets'",
            [],
            |row| row.get(0),
        )?;
        if has_table == 0 {
            return Ok(Vec::new());
        }
        let mut stmt = conn.prepare(
            "SELECT path, scope_kind, scope_id, callee_name, sites_json, overflow_count
               FROM delta_scoped_attribution_buckets
              ORDER BY path, scope_kind, scope_id, callee_name",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let kind_str: String = row.get(1)?;
            let Some(scope_kind) =
                crate::scoped_attribution::AttributionScopeKind::parse(&kind_str)
            else {
                continue;
            };
            let sites_json: String = row.get(4)?;
            let sites: Vec<crate::scoped_attribution::ScopedAttributionSite> =
                serde_json::from_str(&sites_json)?;
            let overflow_count: i64 = row.get(5)?;
            out.push(DeltaScopedAttributionBucketRecord {
                path: row.get(0)?,
                scope_kind,
                scope_id: row.get(2)?,
                callee_name: row.get(3)?,
                sites,
                overflow_count: u32::try_from(overflow_count.max(0)).unwrap_or(u32::MAX),
            });
        }
        Ok(out)
    }
}

/// Record one live file's subsystem row and the subsystem edges its imports
/// imply, so a stacked architecture query sees the lane's edits. Every delta
/// writer that upserts an extraction calls this; the rows cascade away with
/// the file's `delta_files` row. The caller has run [`DELTA_ARCH_DDL`].
///
/// `delta_file_subsystems` intentionally stores per-file rows only (keyed by
/// `path`); intermediate ancestor subsystems (`file_count = 0`) are
/// materialized identically to cold builds in
/// `devmap_query::architecture::merge_architecture_structure` on stacked reads.
fn insert_file_architecture(
    conn: &Connection,
    rel_path: &str,
    extraction: &Extraction,
    edges: &[DeltaEdgeRecord],
) -> Result<()> {
    let subsystem_id = crate::architecture::subsystem_id_for_path(rel_path);
    let (layer_name, _) = crate::architecture::infer_layer(&subsystem_id, &[rel_path]);
    let is_entry_point = crate::architecture::is_entry_point_extraction(extraction);
    conn.execute(
        "INSERT OR REPLACE INTO delta_file_subsystems
                (path, subsystem_id, layer_name, is_entry_point, symbol_count)
             VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            rel_path,
            subsystem_id,
            layer_name,
            is_entry_point as i32,
            extraction.symbols.len() as i64,
        ],
    )?;
    let mut seen_sub_edges = std::collections::BTreeSet::new();
    for edge in edges {
        if edge.edge_kind == "Imports" {
            let target_file =
                crate::architecture::resolve_relative_import_path(rel_path, &edge.target_symbol);
            if let Some(target_file) = target_file {
                let target_subsystem = crate::architecture::subsystem_id_for_path(&target_file);
                if target_subsystem != subsystem_id
                    && seen_sub_edges.insert((target_subsystem.clone(), target_file.clone()))
                {
                    conn.execute(
                        "INSERT INTO delta_subsystem_edges
                                (path, source_subsystem, target_subsystem, source_file, target_file)
                             VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![
                            rel_path,
                            subsystem_id,
                            target_subsystem,
                            rel_path,
                            target_file,
                        ],
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// Empty a delta that another extractor wrote. A write stamps the whole file
/// with the current number, so rows from before may not stay beside it: they
/// would pass for current, and may hold text that is withheld by now. The next
/// sync finds their paths uncovered and reads the files again.
///
/// The number is written last: until then the pages of deleted rows, these and
/// earlier ones, are still in the file, and the next open starts over.
fn empty_if_outdated(conn: &mut Connection) -> Result<()> {
    const OUTDATED: &str = "outdated";
    let current = devmap_extract::cache::EXTRACTION_SCHEMA_VERSION;
    if read_extraction_schema_version(conn)?.as_deref() == Some(current) {
        return Ok(());
    }
    let stamp = "INSERT OR REPLACE INTO delta_meta (key, value) VALUES (?1, ?2)";
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let tables = tx
        .prepare(
            "SELECT name FROM sqlite_master
              WHERE type = 'table' AND name NOT LIKE 'sqlite!_%' ESCAPE '!'",
        )?
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for table in tables {
        tx.execute(&format!("DELETE FROM \"{table}\""), [])?;
    }
    tx.execute(stamp, params![EXTRACTION_SCHEMA_VERSION_KEY, OUTDATED])?;
    tx.commit()?;
    conn.execute_batch("VACUUM")?;
    conn.execute(stamp, params![EXTRACTION_SCHEMA_VERSION_KEY, current])?;
    Ok(())
}

fn read_extraction_schema_version(conn: &Connection) -> Result<Option<String>> {
    let has_meta: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'delta_meta'",
        [],
        |row| row.get(0),
    )?;
    if has_meta == 0 {
        return Ok(None);
    }
    conn.query_row(
        "SELECT value FROM delta_meta WHERE key = ?1",
        params![EXTRACTION_SCHEMA_VERSION_KEY],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("devmap-delta-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    fn names_in(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A delta file with one row, and a second connection holding it exclusively
    /// (as a `seed --sync-delta` mid-commit does) until the returned connection
    /// is rolled back.
    fn exclusively_held_delta(tag: &str) -> (PathBuf, PathBuf, rusqlite::Connection) {
        let dir = temp_dir(tag);
        let path = dir.join("delta.sqlite");
        {
            let writer = DeltaStore::open(&path).unwrap();
            writer
                .tombstone_file("src/a.rs", "CAS_TOMBSTONE", 1)
                .unwrap();
        }
        let holder = rusqlite::Connection::open(&path).unwrap();
        let _: String = holder
            .query_row("PRAGMA locking_mode=EXCLUSIVE", [], |r| r.get(0))
            .unwrap();
        holder.execute_batch("BEGIN EXCLUSIVE;").unwrap();
        (dir, path, holder)
    }

    /// A reader that opens between a writer creating `delta.sqlite` and
    /// committing its schema finds no delta tables. Nothing has been written,
    /// so that is no delta, as a missing file is; before this the open returned
    /// a store whose first read failed with "no such table: delta_files"
    /// (`a3_sync_delta_racing_a_reader_never_refuses_or_serves_a_torn_delta`).
    #[test]
    fn a_delta_whose_schema_is_not_committed_yet_reads_as_no_delta() {
        let dir = temp_dir("schema-not-committed");
        let path = dir.join("delta.sqlite");
        // What a writer leaves before its schema commits: the file exists and
        // holds no table.
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch("PRAGMA user_version = 0;")
            .unwrap();
        assert!(path.is_file());
        match DeltaStore::open_read_only(&path) {
            Ok(None) => {}
            Ok(Some(_)) => panic!("a delta with no tables opened as a store"),
            Err(error) => panic!("an uncommitted delta was refused: {error:#}"),
        }
        // Not a permanent state: the next writer open (every `seed --sync-delta`
        // goes through `DeltaStore::open`) creates the schema in this same file,
        // and the delta then reads as a store.
        let writer = DeltaStore::open(&path).unwrap();
        writer
            .tombstone_file("src/a.rs", "CAS_TOMBSTONE", 1)
            .unwrap();
        drop(writer);
        let healed = DeltaStore::open_read_only(&path)
            .unwrap()
            .expect("a writer's open heals a schema-less delta");
        assert_eq!(healed.dirty_file_count().unwrap(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Part of the schema is never served as a delta: its first read would fail.
    /// The writer creates the schema in one transaction, so only damage or an
    /// older build leaves this, and the open says so.
    #[test]
    fn a_delta_with_part_of_its_schema_is_refused_by_name() {
        let dir = temp_dir("schema-partial");
        let path = dir.join("delta.sqlite");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute_batch(
                "CREATE TABLE delta_files (path TEXT PRIMARY KEY, content_hash TEXT NOT NULL, \
                 tombstoned INTEGER NOT NULL, extraction_json TEXT, updated_at_ms INTEGER NOT NULL);",
            )
            .unwrap();
        let error = match DeltaStore::open_read_only(&path) {
            Ok(None) => panic!("a delta with a table was read as no delta"),
            Ok(Some(_)) => {
                panic!("a delta missing delta_symbols and delta_edges opened as a store")
            }
            Err(error) => error,
        };
        let text = format!("{error:#}");
        assert!(
            text.contains("1 of the 3 delta tables") && text.contains("seed --sync-delta"),
            "{text}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A reader polling while a writer creates the delta must see no delta or
    /// a complete one on every poll: never a refusal. Fresh paths, many rounds.
    #[test]
    fn a_reader_beside_the_first_creation_of_a_delta_is_never_refused() {
        let dir = temp_dir("first-create");
        let mut refusals: Vec<String> = Vec::new();
        let mut refused_rounds = 0usize;
        for round in 0..300 {
            let path = dir.join(format!("delta-{round}.sqlite"));
            let barrier = std::sync::Barrier::new(2);
            let done = std::sync::atomic::AtomicBool::new(false);
            let before = refusals.len();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    barrier.wait();
                    DeltaStore::open(&path).expect("the writer creates the delta");
                    done.store(true, std::sync::atomic::Ordering::Release);
                });
                barrier.wait();
                loop {
                    let finished = done.load(std::sync::atomic::Ordering::Acquire);
                    match DeltaStore::open_read_only(&path) {
                        Ok(Some(store)) => {
                            if let Err(err) = store.load_snapshot() {
                                refusals.push(format!("{err:#}"));
                            }
                        }
                        Ok(None) => {}
                        Err(err) => refusals.push(format!("{err:#}")),
                    }
                    if finished {
                        break;
                    }
                }
            });
            refused_rounds += usize::from(refusals.len() > before);
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            refusals.is_empty(),
            "{refused_rounds} of 300 creations refused a polling reader ({} refusals); first: {:?}",
            refusals.len(),
            refusals.first()
        );
    }

    /// The schema a writer creates is whole: a fresh delta reads as a store.
    #[test]
    fn a_freshly_created_delta_reads_as_an_empty_store() {
        let dir = temp_dir("schema-fresh");
        let path = dir.join("delta.sqlite");
        drop(DeltaStore::open(&path).unwrap());
        let reader = DeltaStore::open_read_only(&path)
            .unwrap()
            .expect("a created delta is a store");
        assert_eq!(reader.dirty_file_count().unwrap(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    /// A reader with a caller-supplied bound gives up on a writer that outlasts
    /// it with the typed [`DeltaBusy`], long before the 5 s default, and keeps
    /// the "wait for that writer" wording. It is not damage and not empty.
    /// (Card ft-983bd7bc: without the bound this open blocked for the full 5 s.)
    #[test]
    fn open_read_only_within_returns_a_typed_busy_inside_its_bound() {
        let (dir, path, holder) = exclusively_held_delta("busy-open");
        let began = std::time::Instant::now();
        let refused = DeltaStore::open_read_only_within(&path, Duration::from_millis(50));
        let took = began.elapsed();
        let error = match refused {
            Ok(_) => panic!("a reader cannot read through an exclusive writer"),
            Err(error) => error,
        };
        assert!(
            took < Duration::from_secs(2),
            "bounded open took {took:?} against a 50 ms bound (default is {DEFAULT_READ_WAIT:?})"
        );
        let busy = error
            .downcast_ref::<DeltaBusy>()
            .unwrap_or_else(|| panic!("not tagged busy: {error:#}"));
        assert_eq!(busy.path, path);
        assert!(
            error.downcast_ref::<DeltaDamaged>().is_none(),
            "a busy delta is not a damaged one: {error:#}"
        );
        let text = format!("{error:#}");
        assert!(
            text.contains("another process holds a write lock on it")
                && text.contains("wait for that writer"),
            "{text}"
        );
        // EXCLUSIVE locking mode keeps the file lock past ROLLBACK: only closing
        // the connection releases the delta.
        holder.execute_batch("ROLLBACK;").unwrap();
        drop(holder);
        let reader = DeltaStore::open_read_only_within(&path, Duration::from_millis(50))
            .unwrap()
            .expect("exists");
        assert_eq!(reader.dirty_file_count().unwrap(), 1);
        drop(reader);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The bound also covers reads after the open, and `limit_wait` lowers it to
    /// what a deadline has left: a writer that arrives after the open is refused
    /// as busy, promptly, never read as an empty delta.
    #[test]
    fn a_read_after_the_open_honours_the_bound_and_limit_wait() {
        let dir = temp_dir("busy-read");
        let path = dir.join("delta.sqlite");
        {
            let writer = DeltaStore::open(&path).unwrap();
            writer
                .tombstone_file("src/a.rs", "CAS_TOMBSTONE", 1)
                .unwrap();
        }
        let reader = DeltaStore::open_read_only_within(&path, DEFAULT_READ_WAIT)
            .unwrap()
            .expect("exists");
        reader.limit_wait(Duration::from_millis(50)).unwrap();
        let holder = rusqlite::Connection::open(&path).unwrap();
        let _: String = holder
            .query_row("PRAGMA locking_mode=EXCLUSIVE", [], |r| r.get(0))
            .unwrap();
        holder.execute_batch("BEGIN EXCLUSIVE;").unwrap();
        let began = std::time::Instant::now();
        let error = reader
            .load_snapshot()
            .expect_err("a snapshot cannot be read through an exclusive writer");
        assert!(
            began.elapsed() < Duration::from_secs(2),
            "{:?}",
            began.elapsed()
        );
        assert!(
            error.downcast_ref::<DeltaBusy>().is_some(),
            "not tagged busy: {error:#}"
        );
        assert!(error.downcast_ref::<DeltaDamaged>().is_none());
        holder.execute_batch("ROLLBACK;").unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A read of `delta.sqlite` writes nothing: after its last writer closes (and
    /// checkpoints) no `-wal`/`-shm` exists, and opening it read-only must not
    /// create them, even when the directory is writable; a read-only directory
    /// must still open.
    #[cfg(unix)]
    #[test]
    fn open_read_only_creates_no_sidecar_and_opens_in_a_read_only_directory() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("readonly");
        let path = dir.join("delta.sqlite");
        {
            let writer = DeltaStore::open(&path).unwrap();
            writer
                .tombstone_file("src/a.rs", "CAS_TOMBSTONE", 1)
                .unwrap();
        }
        assert_eq!(
            names_in(&dir),
            vec!["delta.sqlite".to_string()],
            "fixture: a closed writer leaves one file"
        );

        let reader = DeltaStore::open_read_only(&path).unwrap().expect("exists");
        assert_eq!(reader.dirty_file_count().unwrap(), 1);
        assert_eq!(reader.load_snapshot().unwrap().files.len(), 1);
        drop(reader);
        assert_eq!(
            names_in(&dir),
            vec!["delta.sqlite".to_string()],
            "a read created a sidecar"
        );

        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let reader = DeltaStore::open_read_only(&path);
        let rows = reader
            .as_ref()
            .ok()
            .and_then(|r| r.as_ref())
            .map(|r| r.dirty_file_count().unwrap());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(
            reader.is_ok(),
            "a read-only directory must still open: {:?}",
            reader.err()
        );
        assert_eq!(rows, Some(1));
        assert_eq!(names_in(&dir), vec!["delta.sqlite".to_string()]);
        assert!(DeltaStore::open_read_only(dir.join("missing.sqlite"))
            .unwrap()
            .is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// While a writer holds the database open its `-wal` exists, and a read
    /// must see that writer's committed rows (an immutable open would not).
    #[test]
    fn open_read_only_sees_rows_a_live_writer_has_committed() {
        let dir = temp_dir("livewriter");
        let path = dir.join("delta.sqlite");
        let writer = DeltaStore::open(&path).unwrap();
        writer
            .tombstone_file("src/a.rs", "CAS_TOMBSTONE", 1)
            .unwrap();
        writer
            .tombstone_file("src/b.rs", "CAS_TOMBSTONE", 2)
            .unwrap();
        let reader = DeltaStore::open_read_only(&path).unwrap().expect("exists");
        assert_eq!(reader.dirty_file_count().unwrap(), 2);
        drop(reader);
        drop(writer);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A reader that opened while no writer was running must follow a writer
    /// that then starts, commits and closes: an immutable open would assume the
    /// file never changes and could serve the old page, a torn one, or an error.
    #[test]
    fn open_read_only_follows_a_writer_that_starts_after_the_reader_opened() {
        let dir = temp_dir("lateWriter");
        let path = dir.join("delta.sqlite");
        {
            let writer = DeltaStore::open(&path).unwrap();
            writer
                .tombstone_file("src/a.rs", "CAS_TOMBSTONE", 1)
                .unwrap();
        }
        let reader = DeltaStore::open_read_only(&path).unwrap().expect("exists");
        assert_eq!(reader.dirty_file_count().unwrap(), 1);
        {
            let writer = DeltaStore::open(&path).unwrap();
            for i in 0..50 {
                writer
                    .tombstone_file(&format!("src/late_{i}.rs"), "CAS_TOMBSTONE", 10 + i)
                    .unwrap();
            }
        }
        assert_eq!(
            reader.dirty_file_count().unwrap(),
            51,
            "a reader opened before the writer must see what the writer committed"
        );
        assert_eq!(reader.load_snapshot().unwrap().files.len(), 51);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A delta an earlier build left in WAL mode, in a read-only directory: it
    /// is either read correctly or refused with a reason, never read stale or
    /// empty (no immutable fallback that would miss a live `-wal`).
    #[cfg(unix)]
    #[test]
    fn a_legacy_wal_delta_in_a_read_only_directory_is_read_correctly_or_refused_never_stale() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("legacywal");
        let path = dir.join("delta.sqlite");
        // A live writer: its rows sit in the `-wal`, not in the main file, so an
        // immutable read of the main file alone would answer 0.
        let conn = Connection::open(&path).unwrap();
        let _: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
            .unwrap();
        conn.execute_batch("PRAGMA wal_autocheckpoint = 0;")
            .unwrap();
        conn.execute_batch(DELTA_SCHEMA_DDL).unwrap();
        conn.execute(
            "INSERT INTO delta_files (path, content_hash, tombstoned, extraction_json, updated_at_ms)
             VALUES ('src/a.rs', 'x', 1, NULL, 1)",
            [],
        )
        .unwrap();
        assert!(
            dir.join("delta.sqlite-wal").is_file(),
            "the rows must be in the -wal"
        );
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();
        let opened = DeltaStore::open_read_only(&path);
        let rows = match &opened {
            Ok(Some(store)) => Some(store.dirty_file_count().unwrap()),
            _ => None,
        };
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        drop(conn);
        match opened {
            Ok(Some(_)) => assert_eq!(rows, Some(1), "an answer must be the committed rows"),
            Ok(None) => panic!("the delta exists"),
            Err(err) => {
                let text = format!("{err:#}");
                assert!(
                    text.contains("read-only") && text.contains("not empty"),
                    "{text}"
                );
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Leave `dir/delta.sqlite` + a hot `-journal`, as a writer killed mid-commit
    /// does: the copy is taken while a spilling transaction is open, then the
    /// writer is dropped, so nothing in `dir` holds a lock.
    pub(crate) fn hot_journal_delta(dir: &Path) -> PathBuf {
        let src = temp_dir("hotsrc");
        let path = dir.join("delta.sqlite");
        std::fs::create_dir_all(dir).unwrap();
        {
            let w = DeltaStore::open(src.join("delta.sqlite")).unwrap();
            w.tombstone_file("src/a.rs", "CAS_TOMBSTONE", 1).unwrap();
        }
        let mut conn = Connection::open(src.join("delta.sqlite")).unwrap();
        conn.execute_batch("PRAGMA cache_size = 1;").unwrap();
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        for i in 0..400 {
            tx.execute(
                "INSERT INTO delta_files (path, content_hash, tombstoned, extraction_json, updated_at_ms)
                 VALUES (?1, 'x', 1, ?2, 1)",
                params![format!("src/spill_{i}.rs"), "y".repeat(2000)],
            )
            .unwrap();
        }
        assert!(
            src.join("delta.sqlite-journal").metadata().unwrap().len() > 0,
            "fixture: a live journal"
        );
        std::fs::copy(src.join("delta.sqlite"), &path).unwrap();
        std::fs::copy(
            src.join("delta.sqlite-journal"),
            dir.join("delta.sqlite-journal"),
        )
        .unwrap();
        drop(tx);
        drop(conn);
        let _ = std::fs::remove_dir_all(&src);
        path
    }

    /// FIX-A: a read-only open cannot roll a hot journal back; it names the
    /// cause and the recovery command, and a writable open recovers.
    #[test]
    fn a_hot_rollback_journal_is_refused_read_only_with_the_recovery_command_and_a_writer_recovers()
    {
        let dir = temp_dir("hotjournal");
        let path = hot_journal_delta(&dir);
        let err = format!(
            "{:#}",
            DeltaStore::open_read_only(&path).expect_err("a hot journal is refused")
        );
        assert!(err.contains("hot rollback journal"), "{err}");
        assert!(err.contains("devmap seed --sync-delta"), "{err}");
        assert!(!err.contains("WAL-mode delta"), "wrong cause named: {err}");
        drop(DeltaStore::open(&path).unwrap());
        let reader = DeltaStore::open_read_only(&path).unwrap().expect("exists");
        assert_eq!(
            reader.dirty_file_count().unwrap(),
            1,
            "the interrupted transaction rolled back"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// FIX-E: leaving WAL needs exclusive access; a legacy WAL delta another
    /// connection holds open is refused, not silently kept in WAL.
    #[test]
    fn a_delta_that_cannot_leave_wal_is_refused() {
        let dir = temp_dir("stayswal");
        let path = dir.join("delta.sqlite");
        let held = Connection::open(&path).unwrap();
        let _: String = held
            .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
            .unwrap();
        held.execute_batch(DELTA_SCHEMA_DDL).unwrap();
        held.execute_batch("BEGIN; SELECT COUNT(*) FROM delta_files;")
            .unwrap();
        let err = format!("{:#}", DeltaStore::open(&path).expect_err("must refuse"));
        assert!(err.contains("rollback-journal mode"), "{err}");
        held.execute_batch("COMMIT;").unwrap();
        drop(held);
        DeltaStore::open(&path).expect("once nothing holds it, it converts");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Emptying it overwrites what is in it, and a page that was freed earlier
    /// is not: the file is written anew before it counts as current.
    #[test]
    fn an_outdated_delta_is_emptied_with_its_free_pages() {
        let dir = std::env::temp_dir().join(format!("devmap-delta-old-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("delta.sqlite");
        drop(DeltaStore::open(&path).unwrap());
        let conn = Connection::open(&path).unwrap();
        for (file, text) in [("freed.py", "qzfreed9k"), ("held.py", "qzheld9k")] {
            conn.execute(
                "INSERT INTO delta_files (path, content_hash, tombstoned, extraction_json, updated_at_ms)
                 VALUES (?1, 'x', 0, ?2, 1)",
                params![file, text.repeat(2000)],
            )
            .unwrap();
        }
        conn.execute("DELETE FROM delta_files WHERE path = 'freed.py'", [])
            .unwrap();
        conn.execute(
            "UPDATE delta_meta SET value = '148' WHERE key = ?1",
            [EXTRACTION_SCHEMA_VERSION_KEY],
        )
        .unwrap();
        drop(conn);
        let holds = |text: &str| {
            std::fs::read(&path)
                .unwrap()
                .windows(text.len())
                .any(|here| here == text.as_bytes())
        };
        assert!(holds("qzfreed9k") && holds("qzheld9k"));
        let delta = DeltaStore::open(&path).unwrap();
        assert_eq!(
            delta.extraction_schema_version().unwrap().as_deref(),
            Some(devmap_extract::cache::EXTRACTION_SCHEMA_VERSION)
        );
        assert_eq!(delta.dirty_file_count().unwrap(), 0);
        assert!(!holds("qzfreed9k"), "a page that was free before");
        assert!(!holds("qzheld9k"), "a page that was freed now");
        drop(delta);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fresh_delta_persists_extraction_schema_version() {
        let dir = temp_dir("meta-fresh");
        let path = dir.join("delta.sqlite");
        {
            let writer = DeltaStore::open(&path).unwrap();
            assert_eq!(
                writer.extraction_schema_version().unwrap().as_deref(),
                Some(devmap_extract::cache::EXTRACTION_SCHEMA_VERSION)
            );
        }
        let reader = DeltaStore::open_read_only(&path)
            .unwrap()
            .expect("created delta exists");
        assert_eq!(
            reader.extraction_schema_version().unwrap().as_deref(),
            Some(devmap_extract::cache::EXTRACTION_SCHEMA_VERSION)
        );
        assert_eq!(
            reader
                .load_snapshot()
                .unwrap()
                .extraction_schema_version
                .as_deref(),
            Some(devmap_extract::cache::EXTRACTION_SCHEMA_VERSION)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn preexisting_readonly_delta_without_meta_table_never_fails_with_no_such_table() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("meta-preexisting-ro");
        let path = dir.join("delta.sqlite");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE delta_files (path TEXT PRIMARY KEY, content_hash TEXT NOT NULL, \
                 tombstoned INTEGER NOT NULL CHECK (tombstoned IN (0, 1)), extraction_json TEXT, \
                 updated_at_ms INTEGER NOT NULL);
                 CREATE TABLE delta_symbols (path TEXT NOT NULL, qualified_name TEXT NOT NULL, \
                 name TEXT NOT NULL, kind TEXT NOT NULL, span_start INTEGER NOT NULL, \
                 span_end INTEGER NOT NULL, is_exported INTEGER NOT NULL CHECK (is_exported IN (0, 1)), \
                 content_hash INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (path, qualified_name));
                 CREATE TABLE delta_edges (id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL, \
                 source_symbol TEXT NOT NULL, target_symbol TEXT NOT NULL, edge_kind TEXT NOT NULL, \
                 confidence INTEGER NOT NULL CHECK (confidence BETWEEN 0 AND 100));
                 INSERT INTO delta_files (path, content_hash, tombstoned, extraction_json, updated_at_ms) \
                 VALUES ('src/a.rs', 'h1', 1, NULL, 1);",
            )
            .unwrap();
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o555)).unwrap();

        let opened = DeltaStore::open_read_only(&path);
        let res = opened.map(|opt| {
            opt.map(|s| {
                let ver = s.extraction_schema_version().unwrap();
                let snap = s.load_snapshot().unwrap();
                (ver, snap.extraction_schema_version, snap.files.len())
            })
        });

        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        let (ver, snap_ver, file_count) = res
            .expect("pre-existing read-only delta must open without error")
            .expect("delta exists");
        assert_eq!(ver, None);
        assert_eq!(snap_ver, None);
        assert_eq!(file_count, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn apply_batch_and_list_paths_commit_once_and_advance_data_version() {
        let dir = temp_dir("apply-batch");
        let path = dir.join("delta.sqlite");
        let writer = DeltaStore::open(&path).unwrap();
        let reader = DeltaStore::open_read_only(&path)
            .unwrap()
            .expect("delta exists");
        let dv0 = reader.data_version().unwrap();

        // Empty batch must be a no-op with 0 write transactions.
        writer.apply_batch(&[]).unwrap();
        assert_eq!(writer.write_tx_count(), 0);
        assert_eq!(reader.data_version().unwrap(), dv0);

        let ext_a = devmap_extract::extract_file("src/a.rs", "pub fn f() { g(); }\n");
        let ext_b = devmap_extract::extract_file("src/b.rs", "pub fn g() {}\n");
        writer
            .apply_batch(&[
                DeltaBatchOp::Upsert {
                    rel_path: "src/a.rs".into(),
                    content_hash: "h_a".into(),
                    extraction: Box::new(ext_a),
                    edges: vec![DeltaEdgeRecord {
                        path: "src/a.rs".into(),
                        source_symbol: "src/a.rs::f".into(),
                        target_symbol: "g".into(),
                        edge_kind: "Calls".into(),
                        confidence: 80,
                    }],
                    updated_at_ms: 100,
                },
                DeltaBatchOp::Upsert {
                    rel_path: "src/b.rs".into(),
                    content_hash: "h_b".into(),
                    extraction: Box::new(ext_b),
                    edges: vec![],
                    updated_at_ms: 100,
                },
                DeltaBatchOp::Tombstone {
                    rel_path: "src/c.rs".into(),
                    tombstone_marker: "CAS_TOMBSTONE".into(),
                    updated_at_ms: 100,
                },
            ])
            .unwrap();
        assert_eq!(writer.write_tx_count(), 1);
        assert_ne!(
            reader.data_version().unwrap(),
            dv0,
            "PRAGMA data_version must advance after external batch commit"
        );

        let paths = reader.list_paths().unwrap();
        assert_eq!(
            paths,
            BTreeSet::from([
                "src/a.rs".to_string(),
                "src/b.rs".to_string(),
                "src/c.rs".to_string(),
            ])
        );
        assert_eq!(reader.load_snapshot_count(), 0);

        // Remove src/b.rs and tombstone src/a.rs in a second single transaction.
        writer
            .apply_batch(&[
                DeltaBatchOp::Remove {
                    rel_path: "src/b.rs".into(),
                },
                DeltaBatchOp::Tombstone {
                    rel_path: "src/a.rs".into(),
                    tombstone_marker: "CAS_TOMBSTONE".into(),
                    updated_at_ms: 200,
                },
            ])
            .unwrap();
        assert_eq!(writer.write_tx_count(), 2);
        assert_eq!(
            reader.list_paths().unwrap(),
            BTreeSet::from(["src/a.rs".to_string(), "src/c.rs".to_string()])
        );
        let snap = reader.load_snapshot().unwrap();
        assert_eq!(snap.files.len(), 2);
        assert!(snap.files.iter().all(|f| f.tombstoned));
        assert!(snap.edges.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "parse")]
    #[test]
    fn latest_qualified_names_for_paths_matches_extractions_without_decoding() {
        let store = crate::Store::open_in_memory().unwrap();
        let ext_a = devmap_extract::extract_file("src/a.rs", "pub fn alpha() -> usize { 1 }\n");
        let ext_b = devmap_extract::extract_file("src/b.rs", "pub fn beta() -> usize { 2 }\n");
        let expected_a: BTreeSet<String> = ext_a
            .symbols
            .iter()
            .map(|s| s.qualified_name.clone())
            .collect();
        let expected_b: BTreeSet<String> = ext_b
            .symbols
            .iter()
            .map(|s| s.qualified_name.clone())
            .collect();
        let exts = vec![ext_a, ext_b];
        let res = devmap_resolve::Resolver::new().resolve_all(&exts).unwrap();
        let analysis = devmap_analyze::analyze(&exts, &res);
        store.save_generation(&exts, &res, &analysis).unwrap();

        let names = store
            .latest_qualified_names_for_paths(&[
                "src/a.rs".into(),
                "src/missing.rs".into(),
                "src/b.rs".into(),
                "src/a.rs".into(),
            ])
            .unwrap();
        assert_eq!(store.latest_extraction_for_path_calls(), 0);
        assert_eq!(names.get("src/a.rs"), Some(&expected_a));
        assert_eq!(names.get("src/b.rs"), Some(&expected_b));
        assert!(!names.contains_key("src/missing.rs"));
        assert!(store
            .latest_qualified_names_for_paths(&[])
            .unwrap()
            .is_empty());
    }
}
