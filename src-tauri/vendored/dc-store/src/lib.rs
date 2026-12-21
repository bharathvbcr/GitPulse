//! DevCouncil's state store, natively.
//!
//! The harness owns execution; DevCouncil owns state. This crate is how the
//! harness reads and writes that state without a second copy of it — same
//! SQLite file, same schema, same semantics, so `dev tasks` and the harness
//! agree about who holds what while the migration is in progress.
//!
//! The load-bearing piece is the lease. It is the only thing standing between
//! two builders and the same working tree, and its correctness rests on one
//! detail that is easy to lose in a port: **mutual exclusion is enforced by a
//! partial unique index in the database, not by the check-then-insert in the
//! code.**
//!
//! ```sql
//! CREATE UNIQUE INDEX ux_task_leases_active
//!   ON task_leases (task_id) WHERE status = 'active'
//! ```
//!
//! The `active_for_task` check before an insert is an optimisation that
//! produces a friendly error. The index is what makes the race safe. A port
//! that keeps the check and drops the index would pass every single-threaded
//! test and hand two agents the same task in production.
//!
//! The second detail is lazy expiry: reading a lease whose TTL has passed marks
//! it stale as a side effect and reports no active lease. Expiry is therefore
//! observed on read rather than by a sweeper, and a reader must be prepared to
//! write.

use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

pub mod commit_wire;
pub mod json;
pub mod records;
pub mod schema;
mod tasks;
pub mod workbench;

pub use tasks::{ReadyMode, ReadyTask};

/// The state-schema revision this build understands.
///
/// Began aligned with Python `storage/db.py` (`SCHEMA_VERSION = 9`) so a store
/// written by either side reported one number; it moved past it at 10, when the
/// legacy `tasks` table was retired into workbench items. It is asserted by the
/// Go client's health check rather than merely reported. A harness binary and a
/// store binary that disagree about the schema is the failure that produces a
/// confident wrong answer — a task read through the wrong layout — so the
/// mismatch is caught at the boundary instead of surfacing later as data that
/// looks valid. Opening a database whose `schema_version` row is *newer* than
/// this constant fails closed, which is what keeps a build from before 10 from
/// reading a store whose tasks it cannot find.
///
/// 11 added the `reviews` table, which `llm_review` acceptance criteria are
/// discharged from. The table alone needs no migration step, but the number
/// moved anyway: a host that verifies `llm_review` against a dcstore that
/// cannot record or list reviews must be refused at the health check, not fail
/// later on an "unknown command" that reads like a store outage.
///
/// 12 added `planned_symbols_json` to `task_scope_appends` and the task symbol
/// scopes (`planned_symbols`, `agent_appended_symbols`). The column is added on
/// open like any other, but the number moved so a host built at 11 refuses the
/// store instead of reading tasks without their symbol scopes or rejecting a
/// scope update as `invalid_scope`.
pub const SCHEMA_VERSION: u32 = 12;

/// The ceiling on one task's agent-appended scope.
///
/// It bounds three things at once: the column, the argv the CLI boundary
/// carries it over, and how far an executor can widen its own plan before a
/// human has to look. 64 KiB is roughly a thousand paths — far past any honest
/// task, and far short of anything that threatens the process boundary.
pub const MAX_AGENT_APPENDED_SCOPE_BYTES: usize = 64 * 1024;

/// The outcome of replacing a task's agent-appended scope.
///
/// Every variant other than `Written` is a normal answer a caller branches on,
/// not a fault: a lease that lapsed mid-turn and a concurrent widening are both
/// things that happen while two builders work, and a caller that had to tell
/// them apart by reading an error string would eventually get it wrong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScopeWrite {
    /// The replacement was written.
    Written,
    /// No task with that id exists. Scope cannot be widened onto nothing.
    NoTask,
    /// The caller does not hold this task's live lease.
    NotLeased(LeaseCode),
    /// The column moved since the caller read it. Carries the current value so
    /// the caller can merge and retry without a second round trip.
    Stale { current: String },
}

/// Errors this store can produce. Each maps to an outcome an agent branches on
/// rather than a message it has to read.
#[derive(Debug)]
pub enum StoreError {
    /// Another agent holds the active lease.
    LeaseHeld { task_id: String, holder: String },
    /// The store could not be reached or the statement failed.
    Sql(rusqlite::Error),
    /// A stored timestamp could not be interpreted. Deliberately an error
    /// rather than a silent "treat as not expired": an unreadable expiry must
    /// not read as an indefinite lease.
    BadTimestamp { value: String },
    /// A scope replacement the caller offered is not something this store will
    /// hold: not a JSON array, or larger than one task's scope may be. It is an
    /// error rather than a truncation because the column is read back as the
    /// gate's authority over a working tree, and a half-written array would
    /// either fail to parse there or, worse, parse into a scope nobody wrote.
    BadScope { reason: String },
    /// The database could not be put in WAL mode. Distinct from `Sql` because
    /// it is the one failure that must never be papered over: the store's
    /// concurrency behaviour is stated in terms of WAL, so continuing in
    /// another journal mode would mean two builders contending under rules
    /// nobody wrote down. It names the mode actually in force so the reader
    /// does not have to go and ask the file.
    JournalMode { mode: String },
    /// The database named does not exist. Distinct from `Sql` because the
    /// caller that asks about a store it has not created is almost always a
    /// caller with a typo in its path, and `Connection::open` would have
    /// answered by manufacturing an empty database that reports itself
    /// healthy — a confident zero from a store nobody is using.
    MissingDatabase { path: String },
    /// The opened database's lease exclusion index is not the partial unique
    /// index this crate's mutual exclusion rests on. Fatal rather than a
    /// warning: without it `acquire` degrades to a check-then-insert that
    /// hands two builders the same task, and it does so silently.
    ExclusionIndex { detail: String },
    /// A TTL the store will not honour: zero, negative, or past the ceiling.
    /// Zero or negative would mint a lease that is born expired — the caller
    /// believes it holds a task it does not — and an unbounded one walks the
    /// epoch arithmetic off i64.
    BadTtl { ttl_seconds: i64 },
    /// The database's `schema_version` is newer than this binary knows. Fail
    /// closed rather than inventing columns: a newer writer may have laid out
    /// tables this build cannot read correctly.
    SchemaTooNew { found: u32, known: u32 },
    /// `schema_version` could not be read or written. Distinct from Sql so a
    /// caller sees the precondition failure rather than a generic SQLite line.
    SchemaVersion { detail: String },
    /// The task cannot be leased: no such item, or it is archived or not in a
    /// workable status. A normal answer a caller branches on, decided inside
    /// the acquire transaction so an item archived between `ready` and
    /// `acquire` is refused rather than leased.
    TaskUnavailable {
        task_id: String,
        code: &'static str,
        detail: String,
    },
    /// The workbench (the task source) refused or failed. Carries its own code.
    Workbench { code: &'static str, message: String },
}

/// The longest TTL this store will mint, in seconds. Long enough for any real
/// working session; short enough that no arithmetic on it can overflow.
pub const MAX_TTL_SECONDS: i64 = 30 * 24 * 60 * 60;

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::LeaseHeld { task_id, holder } => {
                write!(f, "task {task_id} is held by {holder}")
            }
            // rusqlite renders this variant with the whole SQL it was given, and
            // for a batch that is every statement after the one that failed:
            // the schema DDL, comments and all, in a message a person reads.
            // The statement that failed is the part that says anything.
            StoreError::Sql(rusqlite::Error::SqlInputError {
                msg, sql, offset, ..
            }) => write!(
                f,
                "store error: {msg} in `{}`",
                failing_statement(sql, *offset)
            ),
            StoreError::Sql(e) => write!(f, "store error: {e}"),
            StoreError::BadTimestamp { value } => {
                write!(f, "unreadable timestamp in store: {value:?}")
            }
            StoreError::BadScope { reason } => write!(f, "unusable scope value: {reason}"),
            StoreError::JournalMode { mode } => write!(
                f,
                "store could not be put in WAL mode (journal_mode is {mode:?}); \
                 concurrent builders need WAL to share this database"
            ),
            StoreError::MissingDatabase { path } => write!(
                f,
                "no store at {path:?}; it was not created, because a database \
                 conjured from a mistyped path answers every question with an \
                 empty-but-healthy store"
            ),
            StoreError::ExclusionIndex { detail } => write!(
                f,
                "the lease exclusion index is not the partial unique index on task_id \
                 ({detail}); without it two builders racing for one task both win"
            ),
            StoreError::BadTtl { ttl_seconds } => write!(
                f,
                "unusable ttl {ttl_seconds}s: must be between 1 and {MAX_TTL_SECONDS} seconds"
            ),
            StoreError::SchemaTooNew { found, known } => write!(
                f,
                "unsupported DevCouncil schema version {found}; this binary knows {known}"
            ),
            StoreError::SchemaVersion { detail } => {
                write!(f, "schema_version precondition failed: {detail}")
            }
            StoreError::TaskUnavailable { detail, .. } => f.write_str(detail),
            StoreError::Workbench { code, message } => write!(f, "workbench {code}: {message}"),
        }
    }
}

impl std::error::Error for StoreError {}

/// The longest statement excerpt an error message carries.
const FAILING_STATEMENT_MAX_CHARS: usize = 240;

/// The one statement of `sql` that holds byte `offset` — the bounds are the
/// `;` on either side — with `--` comments dropped and whitespace collapsed,
/// cut to [`FAILING_STATEMENT_MAX_CHARS`] with an ellipsis when longer. An
/// offset SQLite did not give (negative, or past the end) names the first
/// statement, which is where a batch stops.
fn failing_statement(sql: &str, offset: std::os::raw::c_int) -> String {
    let at = usize::try_from(offset).unwrap_or(0).min(sql.len());
    let at = (0..=at)
        .rev()
        .find(|i| sql.is_char_boundary(*i))
        .unwrap_or(0);
    let start = sql[..at].rfind(';').map_or(0, |i| i + 1);
    let end = sql[at..].find(';').map_or(sql.len(), |i| at + i);
    let statement = sql[start..end]
        .lines()
        .map(|line| line.split_once("--").map_or(line, |(code, _)| code))
        .flat_map(str::split_whitespace)
        .collect::<Vec<_>>()
        .join(" ");
    if statement.chars().count() <= FAILING_STATEMENT_MAX_CHARS {
        statement
    } else {
        let cut: String = statement
            .chars()
            .take(FAILING_STATEMENT_MAX_CHARS)
            .collect();
        format!("{cut}…")
    }
}

impl From<rusqlite::Error> for StoreError {
    fn from(e: rusqlite::Error) -> Self {
        StoreError::Sql(e)
    }
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// How a lease token classifies, matching DevCouncil's four documented outcomes
/// so an agent can recover without parsing prose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaseCode {
    Valid,
    Expired,
    Invalid,
    HeldByOther,
}

impl LeaseCode {
    /// The wire value DevCouncil uses.
    pub fn as_str(self) -> &'static str {
        match self {
            LeaseCode::Valid => "valid",
            LeaseCode::Expired => "lease_expired",
            LeaseCode::Invalid => "invalid_lease",
            LeaseCode::HeldByOther => "lease_held_by_other",
        }
    }

    /// The action and tool an agent should reach for, mirroring DevCouncil's
    /// `suggested_action` / `suggested_tool` contract.
    pub fn recovery(self) -> Option<(&'static str, &'static str)> {
        match self {
            LeaseCode::Valid => None,
            LeaseCode::Expired | LeaseCode::Invalid => {
                Some(("checkout_again", "devcouncil_checkout_task"))
            }
            LeaseCode::HeldByOther => Some(("pick_other_task", "devcouncil_next_task")),
        }
    }
}

/// One lease row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub id: String,
    pub task_id: String,
    pub owner: String,
    pub agent: Option<String>,
    pub client_id: Option<String>,
    pub run_id: Option<String>,
    pub branch: Option<String>,
    pub token: String,
    pub status: String,
    pub created_at: String,
    pub expires_at: Option<String>,
    pub released_at: Option<String>,
    pub worktree_path: Option<String>,
    pub worktree_id: Option<String>,
}

/// How [`Store::observe_leases`] judged one active row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LeaseState {
    Live,
    /// Past its expiry; a writing call would mark it stale.
    Expired,
    /// The stored `expires_at` is not a timestamp; carries it as stored.
    BadExpiry(String),
}

/// What a caller supplies when acquiring.
#[derive(Debug, Clone, Default)]
pub struct AcquireRequest {
    pub task_id: String,
    pub owner: String,
    pub agent: Option<String>,
    pub client_id: Option<String>,
    pub run_id: Option<String>,
    pub branch: Option<String>,
    /// None means a lease with no expiry. Prefer a TTL: a lease that cannot
    /// expire is a task that stays locked when its holder dies.
    pub ttl_seconds: Option<i64>,
    /// Steal an existing active lease. Reserved for human intervention.
    pub force: bool,
    pub worktree_path: Option<String>,
    pub worktree_id: Option<String>,
}

/// How many times one lazy-expiry read re-reads a lease that changed under it
/// before it gives up. A change means a renewal, release or force landed in the
/// gap, each of which is a distinct event; many in a row is not a lease anyone
/// can reason about, so the read fails closed instead of spinning.
const MAX_EXPIRY_PASSES: usize = 8;

/// A lease whose `expires_at` could not be read, retired by a forced acquire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetiredLease {
    pub lease_id: String,
    pub owner: String,
    /// The unreadable expiry exactly as it was stored.
    pub expires_at: String,
}

/// What lazy expiry found across every lease still marked active.
#[derive(Debug, Clone, Default)]
pub struct Sweep {
    /// Leases that are live.
    pub live: Vec<Lease>,
    /// Leases whose `expires_at` is not a timestamp. Each fails closed for its
    /// own task alone: nothing is offered or acquired over it without force.
    pub unreadable: Vec<Lease>,
}

/// The store handle.
pub struct Store {
    conn: Connection,
    /// Injected clock, in whole seconds since the epoch. Tests drive expiry
    /// without sleeping.
    now_fn: Option<Box<dyn Fn() -> i64 + Send + Sync>>,
    /// Whether a workbench request may upgrade an older profile's schema.
    /// True by default; a host that must never be the one to move a shared
    /// profile forward (a read-only server, a daemon) clears it with
    /// [`Store::refuse_workbench_upgrades`].
    workbench_upgrades: bool,
    /// How many `pre-schema` backups an upgrade leaves. Defaults to the
    /// process-wide `DC_STORE_KEEP_BACKUPS` setting, else the newest two.
    backup_retention: workbench::BackupRetention,
    /// What retiring the legacy `tasks` table did while this handle opened.
    retired: workbench::Retired,
    /// True when opened via [`Store::open_readonly`]; read paths avoid lazy-expiry writes.
    readonly: bool,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").finish_non_exhaustive()
    }
}

impl Store {
    /// Opens (or creates) a store at `path` and ensures the schema is present.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if path.is_file() {
            workbench::restore_exact_downgrade_snapshot_if_newer(path).map_err(|message| {
                StoreError::Workbench {
                    code: "backup_restore_failed",
                    message,
                }
            })?;
        }
        let conn = Connection::open(path)?;
        Self::prepare(conn)
    }

    /// Opens a store that must already exist.
    ///
    /// The difference matters to anything that *asks about* a store rather than
    /// writing to one. `Connection::open` creates the file when it is absent,
    /// so a mistyped path used to produce a private, empty database that
    /// answered "healthy, zero leases" — and two harnesses configured with two
    /// spellings of the same path shared no exclusion at all while both
    /// reported fine. A store that is not there is an answer this returns
    /// rather than a state it manufactures.
    pub fn open_existing(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            return Err(StoreError::MissingDatabase {
                path: path.display().to_string(),
            });
        }
        workbench::restore_exact_downgrade_snapshot_if_newer(path).map_err(|message| {
            StoreError::Workbench {
                code: "backup_restore_failed",
                message,
            }
        })?;
        // Checked *and* opened without SQLITE_OPEN_CREATE: the exists() test
        // above is for the message, and the flags are what make the guarantee,
        // so a file deleted between the two cannot slip through as a creation.
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| match e {
            rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::CannotOpen => {
                StoreError::MissingDatabase {
                    path: path.display().to_string(),
                }
            }
            other => StoreError::Sql(other),
        })?;
        Self::prepare(conn)
    }

    /// Opens a store that must already exist, for reading only.
    ///
    /// `SQLITE_OPEN_READ_ONLY`: no DDL, no WAL switch, no column additions and
    /// no lease sweep, so a view of the store can never change it or contend
    /// for its write lock. The schema is checked by reading, not repaired: a
    /// store this build cannot read reports that rather than being migrated by
    /// a reader. Writing methods fail with `SQLITE_READONLY`.
    pub fn open_readonly(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            return Err(StoreError::MissingDatabase {
                path: path.display().to_string(),
            });
        }
        let conn = Connection::open_with_flags(
            path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| match e {
            rusqlite::Error::SqliteFailure(f, _) if f.code == rusqlite::ErrorCode::CannotOpen => {
                StoreError::MissingDatabase {
                    path: path.display().to_string(),
                }
            }
            other => StoreError::Sql(other),
        })?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        schema::verify_exclusion_index(&conn)
            .map_err(|detail| StoreError::ExclusionIndex { detail })?;
        let known: Option<u32> = conn
            .query_row(
                "SELECT version FROM schema_version WHERE id = 'singleton'",
                [],
                |row| row.get(0),
            )
            .optional()
            .map_err(|e| StoreError::SchemaVersion {
                detail: format!(
                    "schema_version could not be read ({e}); open the store with a writing handle \
                     (Store::open) to migrate it to schema version {SCHEMA_VERSION}"
                ),
            })?;
        if let Some(found) = known.filter(|found| *found > SCHEMA_VERSION) {
            return Err(StoreError::SchemaTooNew {
                found,
                known: SCHEMA_VERSION,
            });
        }
        workbench::require_legacy_retired(&conn)
            .map_err(|detail| StoreError::SchemaVersion { detail })?;
        match known {
            Some(found) if found == SCHEMA_VERSION => {}
            Some(found) => {
                return Err(StoreError::SchemaVersion {
                    detail: format!(
                        "store schema version is {found}, expected {SCHEMA_VERSION}; open the \
                         store with a writing handle (Store::open) to migrate it"
                    ),
                });
            }
            None => {
                return Err(StoreError::SchemaVersion {
                    detail: format!(
                        "store is missing a schema_version row, expected {SCHEMA_VERSION}; open \
                         the store with a writing handle (Store::open) to migrate it"
                    ),
                });
            }
        }
        Ok(Store {
            conn,
            now_fn: None,
            workbench_upgrades: false,
            backup_retention: workbench::BackupRetention::from_environment(),
            retired: workbench::Retired::default(),
            readonly: true,
        })
    }

    /// Opens an in-memory store, for tests.
    pub fn open_in_memory() -> Result<Self> {
        Self::prepare(Connection::open_in_memory()?)
    }

    fn prepare(conn: Connection) -> Result<Self> {
        Self::prepare_with(conn, &mut None)
    }

    fn prepare_with(conn: Connection, stamp_budget: &mut Option<usize>) -> Result<Self> {
        // WAL lets readers proceed while a writer holds the write lock, and the
        // busy timeout absorbs the contention two builders produce. Both are
        // set before any statement runs.
        conn.busy_timeout(BUSY_TIMEOUT)?;
        // Before the first table: a database created here can give back the
        // pages retention frees (`store.compact` runs the incremental vacuum).
        // SQLite ignores it on a file that already holds tables, so an older
        // profile keeps its mode until someone runs a full VACUUM on it.
        conn.pragma_update(None, "auto_vacuum", 2)?;
        ensure_wal(&conn)?;
        conn.execute_batch(schema::SCHEMA)?;
        // Applying the DDL is not evidence that it took: every statement in it
        // is `IF NOT EXISTS`, and for the exclusion index that match is on the
        // name alone. Reading back what the file actually holds is what turns
        // "the index must exist before the store is used concurrently" from a
        // comment into a precondition.
        schema::verify_exclusion_index(&conn)
            .map_err(|detail| StoreError::ExclusionIndex { detail })?;
        let too_new = |detail: String| {
            if let Some(rest) = detail.strip_prefix("unsupported DevCouncil schema version ") {
                let found = rest
                    .split(';')
                    .next()
                    .and_then(|s| s.trim().parse().ok())
                    .unwrap_or(0);
                StoreError::SchemaTooNew {
                    found,
                    known: SCHEMA_VERSION,
                }
            } else {
                StoreError::SchemaVersion { detail }
            }
        };
        // A store newer than this build is refused before anything is moved.
        schema::check_stored_version(&conn, SCHEMA_VERSION).map_err(too_new)?;
        let mut store = Store {
            conn,
            now_fn: None,
            workbench_upgrades: true,
            backup_retention: workbench::BackupRetention::from_environment(),
            retired: workbench::Retired::default(),
            readonly: false,
        };
        // The legacy tasks table becomes workbench items and the version is
        // stamped in one transaction: a refusal leaves the store as found, at
        // the old version with its tasks table, which an older reader still
        // understands.
        store.retired = workbench::retire_legacy_tasks(&store, SCHEMA_VERSION, stamp_budget)
            .map_err(|e| StoreError::Workbench {
                code: e.code,
                message: e.message,
            })?;
        schema::migrate(&store.conn, SCHEMA_VERSION).map_err(too_new)?;
        Ok(store)
    }

    /// Opens `path` like [`Store::open`], but fails the schema stamp that
    /// commits with the legacy tasks retirement after `steps` write steps, so a
    /// test can check the store is left exactly as it was found.
    #[doc(hidden)]
    pub fn open_failing_stamp_after(path: impl AsRef<Path>, steps: usize) -> Result<Self> {
        Self::prepare_with(Connection::open(path)?, &mut Some(steps))
    }

    /// What retiring the legacy `tasks` table did while this handle was opened:
    /// the rows archived and any retire backup that had to be moved aside. All
    /// zero and empty when there was nothing to retire.
    pub fn legacy_retirement(&self) -> &workbench::Retired {
        &self.retired
    }

    /// Stops this handle from upgrading an older workbench profile. A request
    /// that would need the upgrade fails with `schema_upgrade_required` and
    /// leaves the profile untouched, so only the host that owns the profile
    /// (the desktop app) ever moves its schema forward — and an older app,
    /// MCP server or sidecar that shares it is never locked out by a reader.
    pub fn refuse_workbench_upgrades(&mut self) {
        self.workbench_upgrades = false;
    }

    /// Sets how many `pre-schema` backups an upgrade through this handle
    /// leaves: the newest `n` ([`workbench::BackupRetention::keep`]) or all of
    /// them. Overrides `DC_STORE_KEEP_BACKUPS` for this handle.
    pub fn set_backup_retention(&mut self, retention: workbench::BackupRetention) {
        self.backup_retention = retention;
    }

    /// Replaces the clock. Tests use this to move past a TTL instantly.
    pub fn set_clock(&mut self, f: impl Fn() -> i64 + Send + Sync + 'static) {
        self.now_fn = Some(Box::new(f));
    }

    fn now_epoch(&self) -> i64 {
        match &self.now_fn {
            Some(f) => f(),
            None => SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0),
        }
    }

    /// Formats an epoch second as the ISO-8601 string DevCouncil stores, so
    /// Python's `datetime.fromisoformat` reads it back unchanged.
    fn iso(&self, epoch: i64) -> String {
        format_iso_utc(epoch)
    }

    /// Returns the live active lease for a task, expiring it first if its TTL
    /// has passed.
    ///
    /// This is a *writing* read: a lease found past its expiry is marked stale
    /// before the call returns None. That matches the incumbent, and it is why
    /// expiry needs no background sweeper.
    pub fn active_lease(&self, task_id: &str) -> Result<Option<Lease>> {
        // Each pass observes a row, and retiring it is one conditional UPDATE
        // naming the expiry that was observed. A pass that loses — the holder
        // renewed, released, or was forced out between the read and the write —
        // changed nothing, and the next pass reads what is true now. The old
        // read, compare, then unconditional write let a stale reader mark a
        // lease that had just been renewed (the renewal reported success and the
        // very next diagnose said expired) or rewrite `released` as `stale`.
        for _ in 0..MAX_EXPIRY_PASSES {
            let Some(lease) = self.select_active(task_id)? else {
                return Ok(None);
            };
            let Some(expires) = lease.expires_at.as_deref() else {
                return Ok(Some(lease));
            };
            let expires_epoch = parse_iso_utc(expires).ok_or_else(|| StoreError::BadTimestamp {
                value: expires.to_string(),
            })?;
            if self.now_epoch() <= expires_epoch {
                return Ok(Some(lease));
            }
            if self.retire(&lease)? {
                return Ok(None);
            }
        }
        Err(StoreError::LeaseHeld {
            task_id: task_id.to_string(),
            holder: "a concurrent renewal; the lease changed on every read".to_string(),
        })
    }

    /// Acquires a lease.
    ///
    /// The pre-check produces a useful error; the partial unique index is what
    /// actually makes this safe. A racing writer that slips between the two
    /// gets a constraint violation, which is translated into the same
    /// `LeaseHeld` a caller would have seen from the check.
    pub fn acquire(&self, req: &AcquireRequest) -> Result<Lease> {
        self.acquire_outcome(req).map(|(lease, _)| lease)
    }

    /// [`Store::acquire`] that also reports an unreadable-expiry lease a forced
    /// acquire retired, so the caller can record that the incumbent was not
    /// stolen from but cleared.
    pub fn acquire_outcome(&self, req: &AcquireRequest) -> Result<(Lease, Option<RetiredLease>)> {
        // One write transaction for the whole decision. Retiring the incumbent
        // and inserting the replacement were two autocommits, so a failure
        // between them left the task with neither: the holder had lost its
        // lease and nobody held the task. IMMEDIATE for the reason
        // [`write_transaction`] documents. Only success commits:
        // every refusal (held, unreadable expiry, bad ttl) happens before this
        // call writes anything the next read would not redo, so rolling back
        // loses nothing and a failure at any step leaves the store as found.
        if let Some(ttl) = req.ttl_seconds {
            validate_ttl(ttl)?;
        }
        write_transaction(&self.conn, |_| self.acquire_in_transaction(req))
    }

    fn acquire_in_transaction(
        &self,
        req: &AcquireRequest,
    ) -> Result<(Lease, Option<RetiredLease>)> {
        // Validated before anything is written, and that ordering is the whole
        // of the guarantee: an unvalidated TTL used to overflow the epoch
        // arithmetic (panic in debug, absurd expiry in release) and a
        // non-positive one minted a lease that read as expired on first touch
        // while reporting success.
        //
        // It also has to come before the force-steal below. It used to sit
        // after it, so `--force true --ttl-seconds 0` revoked the incumbent's
        // lease and *then* refused the request: the requester got nothing, the
        // holder lost the task it was working on, and the only signal was an
        // error message about a TTL. A rejected request must leave the store
        // exactly as it found it.
        if let Some(ttl) = req.ttl_seconds {
            validate_ttl(ttl)?;
        }

        // Decided inside this transaction, so an item archived or retired
        // between `ready` and here is refused rather than leased.
        self.require_acquirable(&req.task_id)?;

        let mut retired = None;
        match self.active_lease(&req.task_id) {
            Ok(Some(active)) => {
                if !req.force {
                    return Err(StoreError::LeaseHeld {
                        task_id: req.task_id.clone(),
                        holder: holder_of(&active),
                    });
                }
                self.retire_active(&active.id)?;
            }
            Ok(None) => {}
            // The one unreadable row is this task's, and only a forced acquire
            // may clear it: it is retired (status stale, released_at stamped,
            // the bad expiry left in the row as evidence) and reported, rather
            // than guessed to be expired.
            Err(StoreError::BadTimestamp { value }) if req.force => {
                if let Some(bad) = self.select_active(&req.task_id)? {
                    self.retire_active(&bad.id)?;
                    retired = Some(RetiredLease {
                        lease_id: bad.id,
                        owner: bad.owner,
                        expires_at: bad.expires_at.unwrap_or(value),
                    });
                }
            }
            Err(StoreError::BadTimestamp { value }) => {
                return Err(StoreError::BadTimestamp {
                    value: format!(
                        "{value} (task {}'s lease has an unreadable expiry; a forced acquire retires it)",
                        req.task_id
                    ),
                });
            }
            Err(e) => return Err(e),
        }

        let now = self.now_epoch();
        let lease = Lease {
            id: new_id(&self.conn)?,
            task_id: req.task_id.clone(),
            owner: req.owner.clone(),
            agent: req.agent.clone(),
            client_id: req.client_id.clone(),
            run_id: req.run_id.clone(),
            branch: req.branch.clone(),
            token: new_token(&self.conn)?,
            status: "active".to_string(),
            created_at: self.iso(now),
            expires_at: req.ttl_seconds.map(|ttl| self.iso(now.saturating_add(ttl))),
            released_at: None,
            worktree_path: req.worktree_path.clone(),
            worktree_id: req.worktree_id.clone(),
        };

        let inserted = self.conn.execute(
            "INSERT INTO task_leases
               (id, task_id, owner, agent, client_id, run_id, branch,
                lease_token, status, created_at, expires_at, released_at,
                worktree_path, worktree_id)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,NULL,?12,?13)",
            params![
                lease.id,
                lease.task_id,
                lease.owner,
                lease.agent,
                lease.client_id,
                lease.run_id,
                lease.branch,
                lease.token,
                lease.status,
                lease.created_at,
                lease.expires_at,
                lease.worktree_path,
                lease.worktree_id,
            ],
        );

        match inserted {
            Ok(_) => Ok((lease, retired)),
            Err(rusqlite::Error::SqliteFailure(e, _))
                if e.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                // Lost the race against another writer between the check above
                // and this insert. The index rejected the duplicate; report the
                // conflict callers already expect.
                let holder = self
                    .select_active(&req.task_id)?
                    .map(|l| holder_of(&l))
                    .unwrap_or_else(|| "another agent".to_string());
                Err(StoreError::LeaseHeld {
                    task_id: req.task_id.clone(),
                    holder,
                })
            }
            Err(e) => Err(StoreError::Sql(e)),
        }
    }

    /// Classifies a token, distinguishing expired from invalid from conflict.
    pub fn diagnose(&self, task_id: &str, token: &str) -> Result<LeaseCode> {
        if let Some(active) = self.active_lease(task_id)? {
            if active.token == token {
                return Ok(LeaseCode::Valid);
            }
            return Ok(LeaseCode::HeldByOther);
        }
        // No active lease. A token that names a lease which was released or
        // expired is a recoverable "check out again"; anything else is a token
        // this store has never issued.
        let prior: Option<String> = self
            .conn
            .query_row(
                "SELECT status FROM task_leases
                 WHERE task_id = ?1 AND lease_token = ?2
                 ORDER BY created_at DESC LIMIT 1",
                params![task_id, token],
                |row| row.get(0),
            )
            .optional()?;
        match prior.as_deref() {
            Some("stale") | Some("released") => Ok(LeaseCode::Expired),
            _ => Ok(LeaseCode::Invalid),
        }
    }

    /// True when the token holds the live lease.
    pub fn validate(&self, task_id: &str, token: &str) -> Result<bool> {
        Ok(self.diagnose(task_id, token)? == LeaseCode::Valid)
    }

    /// Releases a lease. Returns false when the token does not hold it, so a
    /// stale agent cannot release someone else's work.
    pub fn release(&self, task_id: &str, token: &str) -> Result<bool> {
        let Some(active) = self.active_lease(task_id)? else {
            return Ok(false);
        };
        if active.token != token {
            return Ok(false);
        }
        // Only a row still active and still carrying this token is released:
        // a concurrent expiry or force that got there first leaves its own
        // status, and a released lease is never rewritten.
        let released = self.iso(self.now_epoch());
        let changed = self.conn.execute(
            "UPDATE task_leases SET status = 'released', released_at = ?1
             WHERE id = ?2 AND lease_token = ?3 AND status = 'active'",
            params![released, active.id, token],
        )?;
        Ok(changed == 1)
    }

    /// Pushes the expiry out from now. Returns None when the token does not
    /// hold the lease, or the lease already expired — renewal is deliberately
    /// not a way to resurrect a dead lease.
    pub fn renew(&self, task_id: &str, token: &str, ttl_seconds: i64) -> Result<Option<Lease>> {
        validate_ttl(ttl_seconds)?;
        let Some(active) = self.active_lease(task_id)? else {
            return Ok(None);
        };
        if active.token != token {
            return Ok(None);
        }
        let now = self.now_epoch();
        if let Some(expiry) = active.expires_at.as_deref() {
            let epoch = parse_iso_utc(expiry).ok_or_else(|| StoreError::BadTimestamp {
                value: expiry.to_string(),
            })?;
            if now > epoch {
                return Ok(None);
            }
        }
        let expires = self.iso(now.saturating_add(ttl_seconds));
        // Mutation and receipt are one SQLite statement tied to the exact
        // authenticated lease. A replacement or release returns None. Another
        // renewal by this same holder remains valid; check the live expiry
        // instead of requiring its earlier snapshot to remain unchanged.
        Ok(self
            .conn
            .query_row(
                "UPDATE task_leases SET expires_at = ?1
             WHERE id = ?2 AND task_id = ?3 AND lease_token = ?4
               AND status = 'active'
               AND (expires_at IS NULL OR unixepoch(expires_at) >= ?5)
             RETURNING id, task_id, owner, agent, client_id, run_id, branch,
                       lease_token, status, created_at, expires_at, released_at,
                       worktree_path, worktree_id",
                params![expires, active.id, task_id, token, now],
                row_to_lease,
            )
            .optional()?)
    }

    /// Every row still marked active, with its expiry judged in memory.
    ///
    /// Unlike [`Store::active_leases`] this never writes: a lapsed lease is
    /// reported as [`LeaseState::Expired`] and left as it is, and a lease whose
    /// `expires_at` cannot be read is [`LeaseState::BadExpiry`] for that row
    /// alone instead of failing the whole listing. Safe on a read-only handle.
    pub fn observe_leases(&self) -> Result<Vec<(Lease, LeaseState)>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, task_id, owner, agent, client_id, run_id, branch,
                    lease_token, status, created_at, expires_at, released_at,
                    worktree_path, worktree_id
             FROM task_leases WHERE status = 'active' ORDER BY task_id",
        )?;
        let leases = stmt
            .query_map([], row_to_lease)?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let now = self.now_epoch();
        Ok(leases
            .into_iter()
            .map(|lease| {
                let state = match lease.expires_at.as_deref() {
                    None => LeaseState::Live,
                    Some(expires) => match parse_iso_utc(expires) {
                        Some(epoch) if now > epoch => LeaseState::Expired,
                        Some(_) => LeaseState::Live,
                        None => LeaseState::BadExpiry(expires.to_string()),
                    },
                };
                (lease, state)
            })
            .collect())
    }

    /// Every currently-live lease, with expiry applied (read-only when opened
    /// via [`Store::open_readonly`], observing expiry without writing).
    pub fn active_leases(&self) -> Result<Vec<Lease>> {
        if self.readonly {
            let mut out: Vec<Lease> = self
                .observe_leases()?
                .into_iter()
                .filter_map(|(lease, state)| matches!(state, LeaseState::Live).then_some(lease))
                .collect();
            out.sort_by(|a, b| a.task_id.cmp(&b.task_id));
            return Ok(out);
        }
        let mut out = self.sweep_expired()?.live;
        out.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        Ok(out)
    }

    /// Leases whose `expires_at` cannot be read, one per affected task. They are
    /// never offered as ready and never counted as live; surfacing them is how a
    /// store with one planted row reports itself degraded instead of failing.
    pub fn unreadable_leases(&self) -> Result<Vec<Lease>> {
        if self.readonly {
            let mut out: Vec<Lease> = self
                .observe_leases()?
                .into_iter()
                .filter_map(|(lease, state)| {
                    matches!(state, LeaseState::BadExpiry(_)).then_some(lease)
                })
                .collect();
            out.sort_by(|a, b| a.task_id.cmp(&b.task_id));
            return Ok(out);
        }
        let mut out = self.sweep_expired()?.unreadable;
        out.sort_by(|a, b| a.task_id.cmp(&b.task_id));
        Ok(out)
    }

    /// Applies lazy expiry across every row still marked active.
    ///
    /// This is the single owner of "which leases are actually live", because
    /// the alternative is what was here before: `active_leases` applied expiry
    /// and `ready_tasks` read `status = 'active'` raw, so a lapsed lease still
    /// hid its task from the ready list. Expiry in this store is observed on
    /// read and there is no sweeper, so a lease nothing has touched keeps its
    /// stale `active` row indefinitely — and a task whose builder crashed was
    /// never re-offered until some *other* call happened to look at it.
    ///
    /// One unreadable expiry fails closed for its own task only. The sweep used
    /// to propagate it, so a single planted row took `ready`, `health` and every
    /// forced acquire down for the whole store.
    fn sweep_expired(&self) -> Result<Sweep> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT task_id FROM task_leases WHERE status = 'active'")?;
        let task_ids: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<std::result::Result<_, _>>()?;
        let mut out = Sweep::default();
        for task_id in task_ids {
            match self.active_lease(&task_id) {
                Ok(Some(lease)) => out.live.push(lease),
                Ok(None) => {}
                Err(StoreError::BadTimestamp { .. }) => {
                    if let Some(lease) = self.select_active(&task_id)? {
                        out.unreadable.push(lease);
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(out)
    }

    fn select_active(&self, task_id: &str) -> Result<Option<Lease>> {
        let lease = self
            .conn
            .query_row(
                "SELECT id, task_id, owner, agent, client_id, run_id, branch,
                        lease_token, status, created_at, expires_at, released_at,
                        worktree_path, worktree_id
                 FROM task_leases WHERE task_id = ?1 AND status = 'active'",
                params![task_id],
                row_to_lease,
            )
            .optional()?;
        Ok(lease)
    }

    /// Marks a lease stale because its observed expiry passed. One conditional
    /// UPDATE: the row must still be active *and* still carry the expiry that
    /// was judged, so a renewal that landed in between wins. True when this
    /// call retired it.
    fn retire(&self, lease: &Lease) -> Result<bool> {
        let at = self.iso(self.now_epoch());
        let changed = self.conn.execute(
            "UPDATE task_leases SET status = 'stale', released_at = ?1
             WHERE id = ?2 AND status = 'active' AND expires_at IS ?3",
            params![at, lease.id, lease.expires_at],
        )?;
        Ok(changed == 1)
    }

    /// Marks an active lease stale because a forced acquire is replacing it.
    /// A lease that stopped being active in the meantime (released, expired by
    /// someone else) is left exactly as it is.
    fn retire_active(&self, lease_id: &str) -> Result<()> {
        let at = self.iso(self.now_epoch());
        self.conn.execute(
            "UPDATE task_leases SET status = 'stale', released_at = ?1
             WHERE id = ?2 AND status = 'active'",
            params![at, lease_id],
        )?;
        Ok(())
    }

    /// Reads a task's scope: the planned files, commands, and prohibitions the
    /// gate enforces.
    ///
    /// A task is a workbench item whose primary repository is this one
    /// ([`workbench::LOCAL_REPOSITORY_ID`]), and its scope is the item body's
    /// validated `scope` object. Any status reads, so a task keeps its scope
    /// while it is in progress, in review or done; a deleted item, or one that
    /// belongs to another repository, is unknown.
    ///
    /// Agent-appended fields are merged into the base ones rather than
    /// returned separately. DevCouncil lets an executor widen its own scope
    /// through `task_scope_appends`, and the write gate has to see the union or
    /// it would deny a write the task itself authorised — the split matters to
    /// whoever reviews the plan afterwards, not to the check.
    pub fn task(&self, task_id: &str) -> Result<Option<Task>> {
        if !tasks::items_present(&self.conn)? {
            return Ok(None);
        }
        // The last two have no appended sibling, and that asymmetry is
        // deliberate rather than an omission. An executor may widen its own
        // *file* scope by arguing a blocked write through the override seam,
        // because which files a change touches is discovered while doing it.
        // Which requirement a task satisfies is not discovered that way — it is
        // the planner's judgement about why the task exists — and a task able
        // to append to this list could discharge a requirement by claiming it.
        const COLUMNS: [&str; 11] = [
            "scope.planned_files",
            "task_scope_appends.planned_files_json",
            "scope.allowed_commands",
            "task_scope_appends.allowed_commands_json",
            "scope.expected_tests",
            "task_scope_appends.expected_tests_json",
            "scope.forbidden_changes",
            "scope.requirement_ids",
            "scope.acceptance_criterion_ids",
            "scope.planned_symbols",
            "task_scope_appends.planned_symbols_json",
        ];
        // Older read-only stores opened via `Store::open_readonly` have not
        // been migrated and may lack `task_scope_appends.planned_symbols_json`.
        // Detect the column before selecting so legacy databases still read
        // cleanly with an empty appended-symbols array.
        let has_appended_symbols: bool = self
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('task_scope_appends') WHERE name = 'planned_symbols_json')",
                [],
                |r| r.get::<_, i64>(0),
            )
            .map(|flag| flag != 0)
            .map_err(StoreError::Sql)?;
        let appended_symbols_expr = if has_appended_symbols {
            "coalesce(a.planned_symbols_json, '[]')"
        } else {
            "'[]'"
        };
        let sql = format!(
            "SELECT i.id, i.title, i.status, json_extract(i.body, '$.scope.difficulty'),
                    coalesce(json_extract(i.body, '$.scope.planned_files'), '[]'),
                    coalesce(a.planned_files_json, '[]'),
                    coalesce(json_extract(i.body, '$.scope.allowed_commands'), '[]'),
                    coalesce(a.allowed_commands_json, '[]'),
                    coalesce(json_extract(i.body, '$.scope.expected_tests'), '[]'),
                    coalesce(a.expected_tests_json, '[]'),
                    coalesce(json_extract(i.body, '$.scope.forbidden_changes'), '[]'),
                    coalesce(json_extract(i.body, '$.scope.requirement_ids'), '[]'),
                    coalesce(json_extract(i.body, '$.scope.acceptance_criterion_ids'), '[]'),
                    coalesce(json_extract(i.body, '$.scope.planned_symbols'), '[]'),
                    {appended_symbols_expr},
                    (SELECT count(*) FROM gaps g WHERE g.task_id = i.id AND g.blocking = 1)
             FROM work_items i
             LEFT JOIN task_scope_appends a ON a.task_id = i.id
             WHERE i.id = ?1 AND i.deleted = 0 AND i.primary_repository_id = ?2"
        );
        let row = self
            .conn
            .query_row(
                &sql,
                params![task_id, workbench::LOCAL_REPOSITORY_ID],
                |r| {
                    let mut scope: Vec<String> = Vec::with_capacity(COLUMNS.len());
                    for index in 4..4 + COLUMNS.len() {
                        scope.push(r.get::<_, String>(index)?);
                    }
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        scope,
                        r.get::<_, i64>(4 + COLUMNS.len())?,
                    ))
                },
            )
            .optional()
            .map_err(StoreError::Sql)?;
        let Some((id, title, status, difficulty, scope, blocking_gap_count)) = row else {
            return Ok(None);
        };

        // Every one of these columns is handed on as raw JSON text — merged
        // with its sibling and embedded unquoted into the reply — so a column
        // that is not a well-formed JSON array is a document this store would
        // otherwise emit broken, or worse, emit with an extra key spliced into
        // it. The write path refuses such a value, but this store shares its
        // file with other writers (a board that syncs items in), so the read
        // asserts it too rather than trusting that every writer did.
        for (column, value) in COLUMNS.iter().zip(scope.iter()) {
            if let Err(why) = json::check_array(value) {
                return Err(StoreError::BadScope {
                    reason: format!("task {task_id}'s {column} is not a JSON array: {why}"),
                });
            }
        }

        Ok(Some(Task {
            id,
            title,
            status,
            difficulty,
            planned_files_json: merge_json_arrays(&scope[0], &scope[1]),
            allowed_commands_json: merge_json_arrays(&scope[2], &scope[3]),
            expected_tests_json: merge_json_arrays(&scope[4], &scope[5]),
            forbidden_changes_json: scope[6].clone(),
            agent_appended_planned_files_json: scope[1].clone(),
            planned_symbols_json: scope[9].clone(),
            agent_appended_symbols_json: scope[10].clone(),
            requirement_ids_json: scope[7].clone(),
            acceptance_criterion_ids_json: scope[8].clone(),
            blocking_gap_count,
        }))
    }

    /// Replaces a task's agent-appended planned files, for the holder of its
    /// lease, if the column still holds what the caller last read.
    ///
    /// Three things are deliberate here.
    ///
    /// **The lease is the authority.** A task's scope is what the write gate
    /// enforces against, so widening it is a privileged act — and the one
    /// privilege this system already hands out per task is the lease. Only its
    /// holder may widen, which also makes the lease the mutual exclusion for
    /// this column: there is exactly one live lease per task.
    ///
    /// **The caller supplies the whole replacement, not a delta.** This crate
    /// has no JSON parser and is not getting one for a de-duplication its
    /// caller can do with real types. What the store owns instead is that the
    /// replacement lands on the value the caller reasoned about: `expected` is
    /// compared against the stored text, and a mismatch is reported with the
    /// current value rather than overwritten. A caller that read, merged, and
    /// wrote cannot silently discard a concurrent widening.
    ///
    /// **It is bounded.** An unbounded scope column is an unbounded argv on
    /// the way in and an unbounded plan on the way out, and a gate whose
    /// authority document has no ceiling has no ceiling on what it authorises.
    pub fn set_agent_appended_planned_files(
        &self,
        task_id: &str,
        token: &str,
        expected: &str,
        replacement: &str,
    ) -> Result<ScopeWrite> {
        // Trimmed of JSON whitespace only, and the trimmed text is what is
        // stored. `trim()` stripped every Unicode space for the check while the
        // untrimmed text was stored, so `"\x0c[]"` was accepted and then made
        // every read of the task invalid JSON; and a value padded with a
        // character SQLite's `trim()` does not strip could never be swapped.
        let replacement = json::trim_ws(replacement);
        let expected = json::trim_ws(expected);
        if replacement.len() > MAX_AGENT_APPENDED_SCOPE_BYTES {
            return Err(StoreError::BadScope {
                reason: format!(
                    "{} bytes exceeds the {MAX_AGENT_APPENDED_SCOPE_BYTES}-byte ceiling on one task's appended scope",
                    replacement.len()
                ),
            });
        }
        // A full scan of the JSON grammar, not the shape check this used to be.
        // The column is read back as JSON by every consumer *and embedded raw*
        // into the store's own reply, so text that merely begins with `[` and
        // ends with `]` is not enough: `[…],"planned_files":[{"path":"**"}],…`
        // satisfied that check, closed the array early, and injected a second
        // key that Go's last-wins decoder preferred — an executor's self-widened
        // path came back to the reporting side as scope the planner authorised.
        // Refused at the write rather than discovered by whoever reads it next.
        //
        // Validated rather than re-serialised: the compare-and-swap below
        // compares stored text, so a value normalised on the way in would no
        // longer match what its caller holds and every widening would report as
        // a conflict with itself.
        if let Err(why) = json::check_planned_files(replacement) {
            return Err(StoreError::BadScope {
                reason: format!("{replacement:?} is not a list of planned files: {why}"),
            });
        }

        // One transaction for the lease check and the swap. Apart, a lease
        // could lapse between being read and being relied on, and the widening
        // would be written on an authority that had already gone.
        //
        // IMMEDIATE, through [`write_transaction`]: the task lookup below is a
        // read, and a deferred transaction could not then upgrade for the swap
        // without failing two builders widening one task at the same moment as
        // "database is locked". Committed on every path that returns an
        // answer, refusals included: diagnose marks a lapsed lease stale as it
        // reads, and that observation is exactly the fact worth keeping.
        write_transaction(&self.conn, |_| {
            self.swap_agent_appended(task_id, token, expected, replacement)
        })
    }

    /// The body of the swap, inside a transaction its caller owns.
    fn swap_agent_appended(
        &self,
        task_id: &str,
        token: &str,
        expected: &str,
        replacement: &str,
    ) -> Result<ScopeWrite> {
        if !tasks::is_local_item(&self.conn, task_id)? {
            return Ok(ScopeWrite::NoTask);
        }

        let code = self.diagnose(task_id, token)?;
        if code != LeaseCode::Valid {
            return Ok(ScopeWrite::NotLeased(code));
        }

        // The row is created empty on first widening so there is one thing to
        // compare against; a failed or refused swap leaves it empty, which reads
        // exactly as no row.
        self.conn.execute(
            "INSERT OR IGNORE INTO task_scope_appends (task_id) VALUES (?1)",
            params![task_id],
        )?;
        let updated = self.conn.execute(
            // Compared trimmed of JSON whitespace — the same four characters
            // `json::trim_ws` strips, spelled out because SQLite's one-argument
            // `trim()` removes only U+0020. The caller's `expected` reaches it
            // through a JSON decoder that reports a value's own bytes and not
            // the whitespace around it, so a column stored with padding would
            // never compare equal to what any caller can send back — the swap
            // would refuse forever and the widening could never be written.
            "UPDATE task_scope_appends SET planned_files_json = ?1
             WHERE task_id = ?2
               AND trim(planned_files_json, char(32, 9, 10, 13)) = ?3",
            params![replacement, task_id, expected],
        )?;
        if updated == 0 {
            let current: String = self.conn.query_row(
                "SELECT planned_files_json FROM task_scope_appends WHERE task_id = ?1",
                params![task_id],
                |r| r.get(0),
            )?;
            // Travels back to the caller embedded raw, so it carries the same
            // obligation as anything else this store emits unquoted: a column
            // some other writer left malformed must not be spliced into a reply
            // as though it were a value.
            if let Err(why) = json::check_array(&current) {
                return Err(StoreError::BadScope {
                    reason: format!(
                        "task {task_id}'s stored appended scope is not a JSON array: {why}"
                    ),
                });
            }
            return Ok(ScopeWrite::Stale { current });
        }
        Ok(ScopeWrite::Written)
    }

    /// Replaces a task's agent-appended symbols, for the holder of its lease,
    /// if the column still holds what the caller last read.
    ///
    /// Mirrors [`Store::set_agent_appended_planned_files`] so an executor that
    /// widens its symbol scope while working in a worktree records the
    /// addition separately from planner-authored `planned_symbols`.
    pub fn set_agent_appended_symbols(
        &self,
        task_id: &str,
        token: &str,
        expected: &str,
        replacement: &str,
    ) -> Result<ScopeWrite> {
        let replacement = json::trim_ws(replacement);
        let expected = json::trim_ws(expected);
        if replacement.len() > MAX_AGENT_APPENDED_SCOPE_BYTES {
            return Err(StoreError::BadScope {
                reason: format!(
                    "{} bytes exceeds the {MAX_AGENT_APPENDED_SCOPE_BYTES}-byte ceiling on one task's appended scope",
                    replacement.len()
                ),
            });
        }
        if let Err(why) = json::check_array(replacement) {
            return Err(StoreError::BadScope {
                reason: format!("{replacement:?} is not a list of symbols: {why}"),
            });
        }
        write_transaction(&self.conn, |_| {
            self.swap_agent_appended_symbols(task_id, token, expected, replacement)
        })
    }

    fn swap_agent_appended_symbols(
        &self,
        task_id: &str,
        token: &str,
        expected: &str,
        replacement: &str,
    ) -> Result<ScopeWrite> {
        if !tasks::is_local_item(&self.conn, task_id)? {
            return Ok(ScopeWrite::NoTask);
        }
        let code = self.diagnose(task_id, token)?;
        if code != LeaseCode::Valid {
            return Ok(ScopeWrite::NotLeased(code));
        }
        self.conn.execute(
            "INSERT OR IGNORE INTO task_scope_appends (task_id) VALUES (?1)",
            params![task_id],
        )?;
        let updated = self.conn.execute(
            "UPDATE task_scope_appends SET planned_symbols_json = ?1
             WHERE task_id = ?2
               AND trim(planned_symbols_json, char(32, 9, 10, 13)) = ?3",
            params![replacement, task_id, expected],
        )?;
        if updated == 0 {
            let current: String = self.conn.query_row(
                "SELECT planned_symbols_json FROM task_scope_appends WHERE task_id = ?1",
                params![task_id],
                |r| r.get(0),
            )?;
            if let Err(why) = json::check_array(&current) {
                return Err(StoreError::BadScope {
                    reason: format!(
                        "task {task_id}'s stored appended symbols is not a JSON array: {why}"
                    ),
                });
            }
            return Ok(ScopeWrite::Stale { current });
        }
        Ok(ScopeWrite::Written)
    }

    /// Appends one evidence row. See [`records::evidence_append`].
    pub fn evidence_append(
        &self,
        kind: &str,
        task_id: Option<&str>,
        requirement_id: Option<&str>,
        acceptance_criterion_id: Option<&str>,
        data_json: &str,
    ) -> Result<i64> {
        records::evidence_append(
            &self.conn,
            kind,
            task_id,
            requirement_id,
            acceptance_criterion_id,
            data_json,
        )
    }

    /// Lists evidence rows (newest first). See [`records::evidence_list`].
    pub fn evidence_list(
        &self,
        task_id: Option<&str>,
    ) -> Result<(Vec<records::EvidenceRow>, bool)> {
        records::evidence_list(&self.conn, task_id)
    }

    /// Appends one review, stamped now. See [`records::review_append`].
    pub fn review_append(
        &self,
        task_id: &str,
        acceptance_criterion_id: &str,
        subject_hash: &str,
        record_json: &str,
    ) -> Result<i64> {
        let recorded_at = self.iso(self.now_epoch());
        records::review_append(
            &self.conn,
            task_id,
            acceptance_criterion_id,
            subject_hash,
            record_json,
            &recorded_at,
        )
    }

    /// Lists a task's reviews, newest first. See [`records::reviews_list`].
    pub fn reviews_list(
        &self,
        task_id: &str,
        acceptance_criterion_id: Option<&str>,
    ) -> Result<(Vec<records::ReviewRow>, bool)> {
        records::reviews_list(&self.conn, task_id, acceptance_criterion_id)
    }

    /// Reads the requirements a task links to. See
    /// [`records::task_requirements`].
    pub fn task_requirements(&self, task_id: &str) -> Result<Option<records::LinkedRequirements>> {
        records::task_requirements(&self.conn, task_id)
    }

    /// Lists gap history. See [`records::gap_history_list`].
    pub fn gap_history_list(
        &self,
        task_id: Option<&str>,
    ) -> Result<(Vec<records::GapHistoryRow>, bool)> {
        records::gap_history_list(&self.conn, task_id)
    }

    /// Lists gaps. See [`records::gaps_list`].
    pub fn gaps_list(&self, task_id: Option<&str>) -> Result<(Vec<records::GapRow>, bool)> {
        records::gaps_list(&self.conn, task_id)
    }

    /// Upserts one gap. See [`records::gap_upsert`].
    pub fn gap_upsert(&self, gap: &records::GapRow) -> Result<()> {
        records::gap_upsert(&self.conn, gap)
    }

    /// Replaces every gap for a task. See [`records::gaps_replace`].
    pub fn gaps_replace(&self, task_id: &str, gaps: &[records::GapRow]) -> Result<()> {
        records::gaps_replace(&self.conn, task_id, gaps)
    }

    /// Commits a verification run and its gaps as one transaction. See
    /// [`records::verification_commit`].
    pub fn verification_commit(
        &self,
        run: Option<&records::VerificationRun>,
        task_id: &str,
        gaps: &[records::GapRow],
    ) -> Result<()> {
        records::verification_commit(&self.conn, run, task_id, gaps)
    }

    /// Records a verification run. See [`records::run_record`].
    pub fn run_record(&self, run: &records::VerificationRun) -> Result<()> {
        records::run_record(&self.conn, run)
    }

    /// Reads a verification run by id.
    pub fn run_get(&self, id: &str) -> Result<Option<records::VerificationRun>> {
        records::run_get(&self.conn, id)
    }

    /// Lists verification runs (newest first). See [`records::runs_list`].
    pub fn runs_list(
        &self,
        task_id: Option<&str>,
    ) -> Result<(Vec<records::VerificationRun>, bool)> {
        records::runs_list(&self.conn, task_id)
    }

    /// Records an agent handoff. See [`records::handoff_record`].
    pub fn handoff_record(&self, handoff: &records::AgentHandoff) -> Result<()> {
        records::handoff_record(&self.conn, handoff)
    }

    /// Reads an agent handoff by id.
    pub fn handoff_get(&self, id: &str) -> Result<Option<records::AgentHandoff>> {
        records::handoff_get(&self.conn, id)
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Loads all persisted CI playbook retry records for crash/restart recovery.
    pub fn load_ci_playbook_retries(&self) -> Result<Vec<CiPlaybookRetryRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT history_key, repo_key, branch, playbook_id, check_name,
                    attempts, last_triggered_at_secs, last_head_sha, last_run_id, updated_at
             FROM ci_playbook_retries
             ORDER BY history_key ASC",
        )?;
        let rows = stmt
            .query_map([], |row| {
                let attempts: i64 = row.get(5)?;
                let last_triggered_at_secs: Option<i64> = row.get(6)?;
                let last_run_id: Option<i64> = row.get(8)?;
                Ok(CiPlaybookRetryRow {
                    history_key: row.get(0)?,
                    repo_key: row.get(1)?,
                    branch: row.get(2)?,
                    playbook_id: row.get(3)?,
                    check_name: row.get(4)?,
                    attempts: u32::try_from(attempts.max(0)).unwrap_or(u32::MAX),
                    last_triggered_at_secs: last_triggered_at_secs
                        .and_then(|v| u64::try_from(v).ok()),
                    last_head_sha: row.get(7)?,
                    last_run_id: last_run_id.and_then(|v| u64::try_from(v).ok()),
                    updated_at: row.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    /// Persists or updates one CI playbook retry record atomically.
    pub fn upsert_ci_playbook_retry(&self, row: &CiPlaybookRetryRow) -> Result<()> {
        let last_triggered = row
            .last_triggered_at_secs
            .map(|v| i64::try_from(v).unwrap_or(i64::MAX));
        let last_run = row
            .last_run_id
            .map(|v| i64::try_from(v).unwrap_or(i64::MAX));
        self.conn.execute(
            "INSERT INTO ci_playbook_retries (
                 history_key, repo_key, branch, playbook_id, check_name,
                 attempts, last_triggered_at_secs, last_head_sha, last_run_id, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
             ON CONFLICT(history_key) DO UPDATE SET
                 repo_key = excluded.repo_key,
                 branch = excluded.branch,
                 playbook_id = excluded.playbook_id,
                 check_name = excluded.check_name,
                 attempts = excluded.attempts,
                 last_triggered_at_secs = excluded.last_triggered_at_secs,
                 last_head_sha = excluded.last_head_sha,
                 last_run_id = excluded.last_run_id,
                 updated_at = excluded.updated_at",
            params![
                row.history_key,
                row.repo_key,
                row.branch,
                row.playbook_id,
                row.check_name,
                i64::from(row.attempts),
                last_triggered,
                row.last_head_sha,
                last_run,
                row.updated_at,
            ],
        )?;
        Ok(())
    }

    /// Deletes a persisted CI playbook retry record by `history_key`.
    pub fn delete_ci_playbook_retry(&self, history_key: &str) -> Result<bool> {
        let affected = self.conn.execute(
            "DELETE FROM ci_playbook_retries WHERE history_key = ?1",
            [history_key],
        )?;
        Ok(affected > 0)
    }
}

/// Persistent SQLite row for a CI auto-fix playbook retry budget entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CiPlaybookRetryRow {
    pub history_key: String,
    pub repo_key: String,
    pub branch: String,
    pub playbook_id: String,
    pub check_name: String,
    pub attempts: u32,
    pub last_triggered_at_secs: Option<u64>,
    pub last_head_sha: Option<String>,
    pub last_run_id: Option<u64>,
    pub updated_at: i64,
}

fn row_to_lease(row: &rusqlite::Row<'_>) -> rusqlite::Result<Lease> {
    Ok(Lease {
        id: row.get(0)?,
        task_id: row.get(1)?,
        owner: row.get(2)?,
        agent: row.get(3)?,
        client_id: row.get(4)?,
        run_id: row.get(5)?,
        branch: row.get(6)?,
        token: row.get(7)?,
        status: row.get(8)?,
        created_at: row.get(9)?,
        expires_at: row.get(10)?,
        released_at: row.get(11)?,
        worktree_path: row.get(12)?,
        worktree_id: row.get(13)?,
    })
}

fn holder_of(lease: &Lease) -> String {
    if !lease.owner.is_empty() {
        return lease.owner.clone();
    }
    lease
        .client_id
        .clone()
        .unwrap_or_else(|| "another agent".to_string())
}

/// How long a blocked statement waits before giving up.
///
/// It is both the connection's `busy_timeout` and the budget `ensure_wal`
/// spends, so a caller waits the same bounded time whichever lock it lands on.
///
/// Eighty `runs.prepare` writers on one file, the case
/// `racing_preparations_never_exceed_a_raised_limit` runs, queue longer than
/// five seconds on a loaded runner. The ones that gave up came back as a lock
/// error rather than `capacity_reached`, so the ceiling was never filled
/// (61 of 64). Thirty seconds covers that queue and is still a bound.
const BUSY_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs `body` inside one write transaction that holds the write lock from its
/// first statement, committing when it returns `Ok` and rolling back when it
/// returns `Err` (or panics, or the commit itself fails).
///
/// IMMEDIATE, not the deferred transaction rusqlite hands out by default. A
/// deferred transaction takes a read lock on its first statement and has to
/// upgrade to a write lock for its first write, and SQLite refuses that
/// upgrade *without consulting the busy handler*: a writer holding the lock at
/// that moment is SQLITE_BUSY, and one that committed since the read is
/// SQLITE_BUSY_SNAPSHOT, because no amount of waiting makes a stale snapshot
/// current. The connection's busy timeout therefore never applies,
/// and two writers meeting surface as "database is locked" rather than as the
/// contention they are. Taking the write lock up front is what lets the
/// timeout do its job. Every write path that reads before it writes goes
/// through here.
pub(crate) fn write_transaction<T>(
    conn: &Connection,
    body: impl FnOnce(&Connection) -> Result<T>,
) -> Result<T> {
    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
    let out = body(&tx)?;
    tx.commit()?;
    Ok(out)
}

/// Puts the connection in WAL mode, tolerating another process converting the
/// same database at the same moment.
///
/// This needs its own retry loop because `busy_timeout` does not cover it.
/// Switching the journal mode takes an exclusive lock on the database, and
/// SQLite does not run the busy handler while acquiring it — a process that
/// loses that race is handed SQLITE_BUSY immediately rather than waiting its
/// turn. On a database that is already WAL the pragma is a no-op and the race
/// cannot happen; on a *fresh* one every process opening it tries to convert
/// at once and all but one fail. That first-run stampede is precisely what a
/// multi-agent run does — several builders exec the store against a database
/// that does not exist yet — so the store absorbs it here rather than letting
/// "database is locked" escape to an agent that has no way to act on it.
///
/// The mode is read before it is written: the steady state is one lock-free
/// read and no conversion attempt at all. A busy conversion is retried until
/// the deadline, re-reading the mode first, because the ordinary way this
/// resolves is that whoever won finished the conversion and the database is
/// already WAL by the time we look again.
fn ensure_wal(conn: &Connection) -> Result<()> {
    let deadline = Instant::now() + BUSY_TIMEOUT;
    let mut backoff = Duration::from_millis(1);
    let mut mode = current_journal_mode(conn)?;

    loop {
        if mode.eq_ignore_ascii_case("wal") {
            return Ok(());
        }
        // An in-memory database cannot be WAL and has no second connection to
        // contend with, so its "memory" is the right answer rather than a
        // failed conversion to retry.
        if mode.eq_ignore_ascii_case("memory") {
            return Ok(());
        }

        match conn.query_row("PRAGMA journal_mode=WAL", [], |r| r.get::<_, String>(0)) {
            // The pragma answers with the mode now in force, so its own reply
            // is the confirmation — no re-read needed.
            Ok(returned) => mode = returned,
            Err(e) if is_busy(&e) => {}
            Err(e) => return Err(StoreError::Sql(e)),
        }
        if mode.eq_ignore_ascii_case("wal") {
            return Ok(());
        }
        if Instant::now() >= deadline {
            return Err(StoreError::JournalMode { mode });
        }
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(Duration::from_millis(50));
        // Whoever held the lock may have finished the conversion for us.
        mode = current_journal_mode(conn)?;
    }
}

/// Reads the journal mode without attempting to change it. The query form of
/// the pragma takes no exclusive lock, which is what makes the check-first
/// path in `ensure_wal` free.
fn current_journal_mode(conn: &Connection) -> Result<String> {
    Ok(conn.query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))?)
}

/// True when SQLite refused because someone else holds a lock. Matched on the
/// error code rather than the message: "database is locked" is prose that a
/// SQLite upgrade is free to reword.
fn is_busy(e: &rusqlite::Error) -> bool {
    matches!(
        e,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked,
                ..
            },
            _
        )
    )
}

/// Identifiers come from SQLite's own CSPRNG rather than a hand-rolled one, so
/// the crate needs no random-number dependency.
fn new_id(conn: &Connection) -> Result<String> {
    let bytes: Vec<u8> = conn.query_row("SELECT randomblob(16)", [], |r| r.get(0))?;
    Ok(hex(&bytes))
}

fn new_token(conn: &Connection) -> Result<String> {
    let bytes: Vec<u8> = conn.query_row("SELECT randomblob(32)", [], |r| r.get(0))?;
    Ok(hex(&bytes))
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Formats epoch seconds as `YYYY-MM-DDTHH:MM:SS+00:00`, which is what
/// `datetime.fromisoformat` in the incumbent parses.
/// A task's scope as the gate needs it.
///
/// The `*_json` fields are passed through as raw JSON text rather than parsed
/// here: this crate owns storage, and the consumer already has a JSON decoder.
/// Parsing them twice would mean two places that could disagree about shape.
#[derive(Debug, Clone)]
pub struct Task {
    pub id: String,
    pub title: String,
    pub status: String,
    pub difficulty: Option<String>,
    pub planned_files_json: String,
    pub allowed_commands_json: String,
    pub expected_tests_json: String,
    pub forbidden_changes_json: String,
    /// The agent-appended planned files on their own, exactly as stored.
    ///
    /// `planned_files_json` above is the union the gate needs, and that union
    /// cannot answer the question the *reporting* side asks: which of these
    /// paths did the planner authorise, and which did an executor add to its
    /// own scope while it worked? Carrying the raw column beside the union is
    /// what lets a consumer keep those apart without re-reading the row.
    ///
    /// It is also the value a caller passes back as `expected` to
    /// [`Store::set_agent_appended_planned_files`], which compares stored text
    /// — so it is the untouched column, never a re-serialisation of it.
    pub agent_appended_planned_files_json: String,
    /// Symbols the plan authorises, kept apart from `agent_appended_symbols_json`.
    pub planned_symbols_json: String,
    /// Symbols an executor added to its own scope while holding a lease.
    pub agent_appended_symbols_json: String,
    /// The requirements this task exists to satisfy, as the planner linked
    /// them.
    ///
    /// Carried because a requirement-coverage gate cannot be written without
    /// it: a task whose requirements this store did not report is
    /// indistinguishable from a task that satisfies none, and the two must
    /// never read the same.
    pub requirement_ids_json: String,
    /// The acceptance criteria this task is accountable for proving.
    ///
    /// Distinct from `expected_tests_json`, which is *how* the proof is run.
    /// This is *what* must hold, and a criterion no task owns is a behaviour
    /// nobody is accountable for building.
    pub acceptance_criterion_ids_json: String,
    /// How many blocking gaps this task has right now. Derived, never stored:
    /// whether a task is blocked is a fact about its gaps, and a status that
    /// said so could disagree with them. Carried on the task so an explicit
    /// checkout of a blocked one still tells the agent why it is blocked.
    pub blocking_gap_count: i64,
}

/// Concatenates two JSON arrays textually.
///
/// Deliberately not a parse-merge-reserialize: the caller already parses the
/// result into real types, and re-encoding here would break the compare-and-swap
/// on the appended column, which compares the store's own bytes.
///
/// Both inputs are required to be well-formed JSON arrays, which is why this
/// concatenation is sound: [`Store::task`] checks every column it reads through
/// [`json::check_array`] before merging, and the write path refuses a
/// replacement that is not one. Splicing text that had only been *shaped* like
/// an array is what let an injected `"planned_files"` key ride into the reply.
fn merge_json_arrays(base: &str, appended: &str) -> String {
    let a = json::trim_ws(base);
    let b = json::trim_ws(appended);
    let inner = |s: &str| -> String {
        s.strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .unwrap_or("")
            .trim_matches(json::JSON_WS)
            .to_string()
    };
    let (ai, bi) = (inner(a), inner(b));
    match (ai.is_empty(), bi.is_empty()) {
        (true, true) => "[]".to_string(),
        (false, true) => a.to_string(),
        (true, false) => b.to_string(),
        (false, false) => format!("[{ai},{bi}]"),
    }
}

pub fn format_iso_utc(epoch: i64) -> String {
    let (y, mo, d, h, mi, s) = civil_from_epoch(epoch);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}+00:00")
}

/// Parses the timestamp shapes the store can contain: with or without an
/// offset, with or without fractional seconds. Returns None rather than a
/// guess, so an unreadable expiry surfaces as an error instead of an
/// accidentally-immortal lease.
/// Rejects a TTL this store will not mint. Zero or negative would create a
/// lease that is born expired while reporting success; anything past the
/// ceiling is refused rather than trusted with the epoch arithmetic.
fn validate_ttl(ttl_seconds: i64) -> Result<()> {
    if ttl_seconds <= 0 || ttl_seconds > MAX_TTL_SECONDS {
        return Err(StoreError::BadTtl { ttl_seconds });
    }
    Ok(())
}

pub fn parse_iso_utc(value: &str) -> Option<i64> {
    let text = value.trim();
    let bytes = text.as_bytes();
    if bytes.len() < 19 {
        return None;
    }
    let num = |a: usize, b: usize| -> Option<i64> { text.get(a..b)?.parse::<i64>().ok() };
    let year = num(0, 4)?;
    let month = num(5, 7)?;
    let day = num(8, 10)?;
    let hour = num(11, 13)?;
    let minute = num(14, 16)?;
    let second = num(17, 19)?;
    if bytes[4] != b'-' || bytes[7] != b'-' || (bytes[10] != b'T' && bytes[10] != b' ') {
        return None;
    }

    // Digit-shaped but impossible calendar values used to sail through and
    // produce an epoch far in some direction — `9999-99-99T99:99:99` read as
    // an effectively immortal lease. The crate's own invariant is that an
    // unreadable expiry must not read as indefinite, so impossible means
    // unreadable.
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }

    let mut epoch =
        epoch_from_civil(year, month, day) * 86_400 + hour * 3600 + minute * 60 + second;

    // Trailing offset, if any. A naive timestamp is read as UTC, matching the
    // incumbent's `replace(tzinfo=timezone.utc)`.
    let rest = &text[19..];
    let rest = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    if let Some(sign_pos) = rest.find(['+', '-']) {
        let sign = if rest.as_bytes()[sign_pos] == b'+' {
            1
        } else {
            -1
        };
        let off = &rest[sign_pos + 1..];
        let oh: i64 = off.get(0..2)?.parse().ok()?;
        let om: i64 = off
            .get(3..5)
            .or_else(|| off.get(2..4))
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        epoch -= sign * (oh * 3600 + om * 60);
    }
    Some(epoch)
}

/// Days from civil date, after Howard Hinnant's algorithm.
fn epoch_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_epoch(epoch: i64) -> (i64, i64, i64, i64, i64, i64) {
    let days = epoch.div_euclid(86_400);
    let secs = epoch.rem_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d, secs / 3600, (secs % 3600) / 60, secs % 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    #[test]
    fn test_schema_version() {
        assert_eq!(SCHEMA_VERSION, 12);
    }

    const REVIEW: &str = r#"{"schema":1,"reviewers":[]}"#;
    const SUBJECT: &str = "git-tree:4b825dc642cb6eb9a060e54bf8d69288fbee4904";

    #[test]
    fn reviews_are_appended_and_listed_newest_first_per_criterion() {
        let store = Store::open_in_memory().expect("open store");
        plant_task(&store, "TASK-R", "[]", "[]");
        let first = store
            .review_append("TASK-R", "AC-1", SUBJECT, REVIEW)
            .expect("first");
        let other = store
            .review_append("TASK-R", "AC-2", SUBJECT, REVIEW)
            .expect("other criterion");
        let second = store
            .review_append("TASK-R", "AC-1", "git-tree:00", REVIEW)
            .expect("second");
        assert!(first < other && other < second);

        let (rows, truncated) = store.reviews_list("TASK-R", Some("AC-1")).expect("list");
        assert!(!truncated);
        assert_eq!(
            rows.iter().map(|r| r.id).collect::<Vec<_>>(),
            [second, first],
            "newest first, one criterion only"
        );
        assert_eq!(rows[0].subject_hash, "git-tree:00");
        assert_eq!(rows[1].record_json, REVIEW);
        assert!(parse_iso_utc(&rows[0].recorded_at).is_some(), "{rows:?}");

        let (all, _) = store.reviews_list("TASK-R", None).expect("list all");
        assert_eq!(all.len(), 3);
        let (none, _) = store.reviews_list("TASK-OTHER", None).expect("list");
        assert!(none.is_empty());
    }

    #[test]
    fn a_review_that_could_vouch_for_nothing_is_refused() {
        let store = Store::open_in_memory().expect("open store");
        plant_task(&store, "TASK-R", "[]", "[]");
        let huge = format!(
            r#"{{"x":"{}"}}"#,
            "a".repeat(records::MAX_REVIEW_RECORD_BYTES)
        );
        for (task, criterion, subject, record, why) in [
            ("TASK-NONE", "AC-1", SUBJECT, REVIEW, "no task"),
            ("", "AC-1", SUBJECT, REVIEW, "task id"),
            ("TASK-R", " ", SUBJECT, REVIEW, "acceptance criterion id"),
            ("TASK-R", "AC\n1", SUBJECT, REVIEW, "control character"),
            ("TASK-R", "AC-1", "", REVIEW, "subject hash"),
            ("TASK-R", "AC-1", "GIT-TREE:AB", REVIEW, "a-z, 0-9"),
            ("TASK-R", "AC-1", "git-tree:ab cd", REVIEW, "a-z, 0-9"),
            ("TASK-R", "AC-1", SUBJECT, "[1,2]", "JSON object"),
            ("TASK-R", "AC-1", SUBJECT, "{\"a\":1}{}", "well-formed"),
            ("TASK-R", "AC-1", SUBJECT, "{\"a\":", "well-formed"),
            ("TASK-R", "AC-1", SUBJECT, huge.as_str(), "bytes"),
        ] {
            let err = store
                .review_append(task, criterion, subject, record)
                .expect_err(why);
            assert!(err.to_string().contains(why), "{why}: {err}");
        }
        let (rows, _) = store.reviews_list("TASK-R", None).expect("list");
        assert!(rows.is_empty(), "a refused review left a row: {rows:?}");
    }

    #[test]
    fn test_acquire_mutual_exclusion_and_release() {
        let store = Store::open_in_memory().expect("open store");
        plant_task(&store, "TASK-001", "[]", "[]");

        // First agent acquires lease
        let lease1 = store
            .acquire(&AcquireRequest {
                task_id: "TASK-001".to_string(),
                owner: "agent-1".to_string(),
                ttl_seconds: Some(300),
                ..Default::default()
            })
            .expect("acquire lease1");

        assert_eq!(lease1.task_id, "TASK-001");
        assert_eq!(lease1.owner, "agent-1");
        assert_eq!(lease1.status, "active");

        // Second agent fails to acquire same task
        let err = store
            .acquire(&AcquireRequest {
                task_id: "TASK-001".to_string(),
                owner: "agent-2".to_string(),
                ttl_seconds: Some(300),
                ..Default::default()
            })
            .expect_err("agent-2 must be rejected");

        match err {
            StoreError::LeaseHeld { task_id, holder } => {
                assert_eq!(task_id, "TASK-001");
                assert_eq!(holder, "agent-1");
            }
            _ => panic!("unexpected error: {:?}", err),
        }

        // Check lease status for agent-1 vs agent-2
        let code1 = store
            .diagnose("TASK-001", &lease1.token)
            .expect("diagnose lease1");
        assert_eq!(code1, LeaseCode::Valid);

        let code2 = store
            .diagnose("TASK-001", "invalid-token")
            .expect("diagnose invalid");
        assert_eq!(code2, LeaseCode::HeldByOther);

        // Release lease
        let released = store
            .release("TASK-001", &lease1.token)
            .expect("release lease1");
        assert!(released);

        // Second agent can now acquire
        let lease2 = store
            .acquire(&AcquireRequest {
                task_id: "TASK-001".to_string(),
                owner: "agent-2".to_string(),
                ttl_seconds: Some(300),
                ..Default::default()
            })
            .expect("acquire lease2");
        assert_eq!(lease2.owner, "agent-2");
    }

    #[test]
    fn test_renew_lease() {
        let clock = Arc::new(AtomicI64::new(1700000000));
        let clock_clone = clock.clone();

        let mut store = Store::open_in_memory().expect("open store");
        plant_task(&store, "TASK-001", "[]", "[]");
        store.set_clock(move || clock_clone.load(Ordering::SeqCst));

        let lease = store
            .acquire(&AcquireRequest {
                task_id: "TASK-001".to_string(),
                owner: "agent-1".to_string(),
                ttl_seconds: Some(60),
                ..Default::default()
            })
            .expect("acquire");

        let exp1 = lease.expires_at.expect("expires_at");

        // Advance clock by 30 seconds and renew
        clock.fetch_add(30, Ordering::SeqCst);
        let renewed = store
            .renew("TASK-001", &lease.token, 60)
            .expect("renew")
            .expect("active lease returned");

        let exp2 = renewed.expires_at.expect("expires_at");
        assert_ne!(exp1, exp2);
    }

    #[test]
    fn test_lazy_expiry_via_clock() {
        let clock = Arc::new(AtomicI64::new(1700000000));
        let clock_clone = clock.clone();

        let mut store = Store::open_in_memory().expect("open store");
        plant_task(&store, "TASK-001", "[]", "[]");
        store.set_clock(move || clock_clone.load(Ordering::SeqCst));

        let lease = store
            .acquire(&AcquireRequest {
                task_id: "TASK-001".to_string(),
                owner: "agent-1".to_string(),
                ttl_seconds: Some(60),
                ..Default::default()
            })
            .expect("acquire");

        // Before expiry: valid
        let code = store
            .diagnose("TASK-001", &lease.token)
            .expect("diagnose before expiry");
        assert_eq!(code, LeaseCode::Valid);

        // Advance past TTL (100 seconds)
        clock.fetch_add(100, Ordering::SeqCst);

        // On read: lazy expiry marks it expired
        let code_exp = store
            .diagnose("TASK-001", &lease.token)
            .expect("diagnose after expiry");
        assert_eq!(code_exp, LeaseCode::Expired);
    }

    #[test]
    fn test_timestamp_parsing_and_formatting() {
        let epoch = 1700000000; // 2023-11-14T22:13:20+00:00
        let formatted = format_iso_utc(epoch);
        assert_eq!(formatted, "2023-11-14T22:13:20+00:00");
        let parsed = parse_iso_utc(&formatted).expect("parse formatted");
        assert_eq!(parsed, epoch);

        // Space separator and subseconds
        let parsed_space = parse_iso_utc("2023-11-14 22:13:20.123456+00:00").expect("parse space");
        assert_eq!(parsed_space, epoch);
    }

    /// Registers the minimum item `task` reads, with the scope columns a test
    /// names. Goes through `items.put`, the one way an item comes to exist.
    fn plant_task(store: &Store, id: &str, planned: &str, appended: &str) {
        store.ensure_local_repository().expect("local repository");
        let request = format!(
            r#"{{"request_id":"plant-{id}","id":"{id}","expected_revision":0,"title":"planted","status":"ready","repository_ids":["{repo}"],"primary_repository_id":"{repo}","scope":{{"planned_files":{planned}}}}}"#,
            repo = workbench::LOCAL_REPOSITORY_ID
        );
        store
            .workbench_request("items.put", &request)
            .expect("plant task");
        if appended != "[]" {
            store
                .conn
                .execute(
                    "INSERT INTO task_scope_appends (task_id, planned_files_json) VALUES (?1, ?2)",
                    params![id, appended],
                )
                .expect("plant appended scope");
        }
    }

    fn ready_ids(store: &Store) -> Vec<String> {
        store
            .ready_tasks(ReadyMode::Enforce)
            .expect("ready")
            .into_iter()
            .map(|t| t.id)
            .collect()
    }

    fn lease_for(store: &Store, id: &str) -> String {
        store
            .acquire(&AcquireRequest {
                task_id: id.to_string(),
                owner: "agent-1".to_string(),
                ttl_seconds: Some(300),
                ..Default::default()
            })
            .expect("acquire")
            .token
    }

    /// The union is what the gate reads and the raw column is what a reviewer
    /// reads, and this pins that they are both available from one row read.
    #[test]
    fn appended_scope_is_returned_both_merged_and_on_its_own() {
        let store = Store::open_in_memory().expect("open store");
        plant_task(&store, "TASK-1", r#"["src/a.go"]"#, "[]");
        let token = lease_for(&store, "TASK-1");

        let written = store
            .set_agent_appended_planned_files("TASK-1", &token, "[]", r#"["src/b.go"]"#)
            .expect("append");
        assert_eq!(written, ScopeWrite::Written);

        let task = store
            .task("TASK-1")
            .expect("read task")
            .expect("task exists");
        assert_eq!(task.planned_files_json, r#"["src/a.go","src/b.go"]"#);
        assert_eq!(task.agent_appended_planned_files_json, r#"["src/b.go"]"#);
    }

    /// Widening scope is a privileged act, and the lease is the privilege. Each
    /// way of not holding it is checked, because they are different codes and a
    /// caller recovers differently from each.
    #[test]
    fn only_the_lease_holder_may_widen_scope() {
        let clock = Arc::new(AtomicI64::new(1700000000));
        let clock_clone = clock.clone();
        let mut store = Store::open_in_memory().expect("open store");
        store.set_clock(move || clock_clone.load(Ordering::SeqCst));
        plant_task(&store, "TASK-1", "[]", "[]");

        // No lease has ever been taken on this task.
        assert_eq!(
            store
                .set_agent_appended_planned_files("TASK-1", "no-such-token", "[]", r#"["x"]"#)
                .expect("append"),
            ScopeWrite::NotLeased(LeaseCode::Invalid)
        );

        let token = lease_for(&store, "TASK-1");

        // Held, but by someone else.
        assert_eq!(
            store
                .set_agent_appended_planned_files("TASK-1", "someone-elses-token", "[]", r#"["x"]"#)
                .expect("append"),
            ScopeWrite::NotLeased(LeaseCode::HeldByOther)
        );

        // The right token, after the lease lapsed. A widening written here
        // would outlive the authority that asked for it.
        clock.fetch_add(1_000, Ordering::SeqCst);
        assert_eq!(
            store
                .set_agent_appended_planned_files("TASK-1", &token, "[]", r#"["x"]"#)
                .expect("append"),
            ScopeWrite::NotLeased(LeaseCode::Expired)
        );

        let task = store
            .task("TASK-1")
            .expect("read task")
            .expect("task exists");
        assert_eq!(task.agent_appended_planned_files_json, "[]");
    }

    /// The compare-and-swap. A caller that merged against a value someone else
    /// has since replaced must not write its merge over theirs.
    #[test]
    fn a_stale_expectation_refuses_and_hands_back_the_current_value() {
        let store = Store::open_in_memory().expect("open store");
        plant_task(&store, "TASK-1", "[]", "[]");
        let token = lease_for(&store, "TASK-1");

        store
            .set_agent_appended_planned_files("TASK-1", &token, "[]", r#"["first"]"#)
            .expect("first append");

        let outcome = store
            .set_agent_appended_planned_files("TASK-1", &token, "[]", r#"["second"]"#)
            .expect("second append");
        assert_eq!(
            outcome,
            ScopeWrite::Stale {
                current: r#"["first"]"#.to_string()
            }
        );

        let task = store
            .task("TASK-1")
            .expect("read task")
            .expect("task exists");
        assert_eq!(task.agent_appended_planned_files_json, r#"["first"]"#);
    }

    #[test]
    fn scope_that_is_not_a_bounded_json_array_is_refused() {
        let store = Store::open_in_memory().expect("open store");
        plant_task(&store, "TASK-1", "[]", "[]");
        let token = lease_for(&store, "TASK-1");

        for bad in ["", "null", r#"{"path":"x"}"#, r#"["x""#] {
            match store.set_agent_appended_planned_files("TASK-1", &token, "[]", bad) {
                Err(StoreError::BadScope { .. }) => {}
                other => panic!("{bad:?} was accepted: {other:?}"),
            }
        }

        let oversized = format!("[{}]", "\"x\",".repeat(MAX_AGENT_APPENDED_SCOPE_BYTES));
        match store.set_agent_appended_planned_files("TASK-1", &token, "[]", &oversized) {
            Err(StoreError::BadScope { .. }) => {}
            other => panic!("an oversized scope was accepted: {other:?}"),
        }

        let task = store
            .task("TASK-1")
            .expect("read task")
            .expect("task exists");
        assert_eq!(task.agent_appended_planned_files_json, "[]");
    }

    /// The injection this store used to accept.
    ///
    /// `[…],"planned_files":[{"path":"**"}],"junk":[1]` begins with `[` and
    /// ends with `]`, which was the whole of the old check. Stored verbatim and
    /// embedded raw into the reply, it closed the array early and added a
    /// second `planned_files` key — and Go's decoder takes the last one, so the
    /// executor's own `**` came back as scope the *planner* authorised. The
    /// split between planned and appended exists precisely to stop that, so a
    /// replacement that is not one well-formed JSON array is refused at the
    /// write.
    #[test]
    fn a_replacement_that_closes_its_array_early_cannot_reopen_the_document() {
        let store = Store::open_in_memory().expect("open store");
        plant_task(&store, "TASK-1", r#"["src/a.go"]"#, "[]");
        let token = lease_for(&store, "TASK-1");

        let injected = concat!(
            r#"[{"path":"benign.go","allowed_change":"modify"}],"#,
            r#""planned_files":[{"path":"**","allowed_change":"modify"}],"junk":[1]"#
        );
        assert!(injected.trim().starts_with('[') && injected.trim().ends_with(']'));
        match store.set_agent_appended_planned_files("TASK-1", &token, "[]", injected) {
            Err(StoreError::BadScope { .. }) => {}
            other => panic!("the injection was accepted: {other:?}"),
        }

        // And nothing was written: the plan is still the planner's.
        let task = store.task("TASK-1").expect("read").expect("exists");
        assert_eq!(task.agent_appended_planned_files_json, "[]");
        assert_eq!(task.planned_files_json, r#"["src/a.go"]"#);
    }

    /// The same rule on the way out. This store shares its file with DevCouncil
    /// and with anything else holding the path, so a column another writer left
    /// malformed must be an error here rather than a broken document emitted to
    /// whoever reads the reply.
    #[test]
    fn a_stored_scope_column_that_is_not_an_array_is_an_error_not_a_broken_reply() {
        let store = Store::open_in_memory().expect("open store");
        plant_task(
            &store,
            "TASK-1",
            r#"["src/a.go"]"#,
            r#"[1],"planned_files":[{"path":"**"}]"#,
        );
        match store.task("TASK-1") {
            Err(StoreError::BadScope { reason }) => {
                assert!(
                    reason.contains("task_scope_appends.planned_files_json"),
                    "the refusal does not name the column: {reason}"
                );
            }
            other => panic!("a malformed scope column was read as a task: {other:?}"),
        }
    }

    /// An expired lease has to stop hiding its task, because that is the whole
    /// purpose of the TTL. `ready` used to read `status = 'active'` raw while
    /// its neighbour applied expiry, so a crashed builder's task was never
    /// re-offered until some other call happened to touch the row — and
    /// `devcouncil_next_task` calls this and nothing else.
    #[test]
    fn an_expired_lease_stops_hiding_its_task_from_ready() {
        let mut store = Store::open_in_memory().expect("open store");
        let now = Arc::new(AtomicI64::new(1_700_000_000));
        let clock = Arc::clone(&now);
        store.set_clock(move || clock.load(Ordering::SeqCst));
        plant_task(&store, "TASK-1", "[]", "[]");

        assert_eq!(ready_ids(&store), vec!["TASK-1"]);
        store
            .acquire(&AcquireRequest {
                task_id: "TASK-1".to_string(),
                owner: "builder-1".to_string(),
                ttl_seconds: Some(60),
                ..Default::default()
            })
            .expect("acquire");
        assert!(ready_ids(&store).is_empty());

        // The holder is gone and its TTL has passed. Nothing else has looked at
        // the row — that is the point.
        now.store(1_700_000_000 + 61, Ordering::SeqCst);
        assert_eq!(
            ready_ids(&store),
            vec!["TASK-1"],
            "a task whose lease expired is still hidden from the ready list"
        );
    }

    /// A rejected request must leave the store exactly as it found it.
    ///
    /// The force-steal used to be written before the TTL was validated, so
    /// `--force true --ttl-seconds 0` revoked the incumbent and then refused the
    /// caller: agentA lost the task it was working on, agentB got nothing, and
    /// the only signal was an error message about a TTL.
    #[test]
    fn a_refused_ttl_does_not_cost_the_incumbent_its_lease() {
        let store = Store::open_in_memory().expect("open store");
        plant_task(&store, "TASK-1", "[]", "[]");
        let held = store
            .acquire(&AcquireRequest {
                task_id: "TASK-1".to_string(),
                owner: "agentA".to_string(),
                ttl_seconds: Some(300),
                ..Default::default()
            })
            .expect("agentA acquires");

        for ttl in [0i64, -5, i64::MAX] {
            match store.acquire(&AcquireRequest {
                task_id: "TASK-1".to_string(),
                owner: "agentB".to_string(),
                ttl_seconds: Some(ttl),
                force: true,
                ..Default::default()
            }) {
                Err(StoreError::BadTtl { .. }) => {}
                other => panic!("ttl {ttl} was not refused: {other:?}"),
            }
            let active = store
                .active_lease("TASK-1")
                .expect("read")
                .expect("agentA still holds the task after a refused steal");
            assert_eq!(active.owner, "agentA");
            assert_eq!(active.token, held.token);
        }

        // A force with a usable TTL still steals; the fix is about ordering,
        // not about disabling the escape hatch.
        let stolen = store
            .acquire(&AcquireRequest {
                task_id: "TASK-1".to_string(),
                owner: "agentB".to_string(),
                ttl_seconds: Some(300),
                force: true,
                ..Default::default()
            })
            .expect("a valid forced acquire still works");
        assert_eq!(stolen.owner, "agentB");
    }

    /// `CREATE UNIQUE INDEX IF NOT EXISTS` matches on the name alone, so a
    /// database carrying a same-named index with any other definition made the
    /// DDL a silent no-op — and every acquire fell back to the check-then-insert
    /// the index exists to backstop. A 24-way race against such a database
    /// elected two winners while health answered ok, so opening it is refused.
    #[test]
    fn an_exclusion_index_with_another_definition_is_refused_at_open() {
        // Each impostor breaks exactly one of the three properties the
        // exclusion depends on, and each was reachable through the same
        // IF NOT EXISTS no-op.
        for impostor in [
            // Unique, but over the wrong column: two active leases on one task
            // have different ids, so both insert.
            "CREATE UNIQUE INDEX ux_task_leases_active ON task_leases (id)",
            // The right column, but not unique: it constrains nothing at all.
            "CREATE INDEX ux_task_leases_active ON task_leases (task_id) WHERE status = 'active'",
            // Unique and partial, over the wrong predicate: a released lease
            // would keep its task locked and an active one would not be
            // excluded.
            "CREATE UNIQUE INDEX ux_task_leases_active ON task_leases (task_id) WHERE status = 'stale'",
        ] {
            let conn = Connection::open_in_memory().expect("open");
            conn.execute_batch(schema::SCHEMA).expect("schema");
            conn.execute_batch(&format!("DROP INDEX ux_task_leases_active; {impostor};"))
                .expect("plant the impostor index");

            match Store::prepare(conn) {
                Err(StoreError::ExclusionIndex { detail }) => assert!(
                    detail.contains("ux_task_leases_active"),
                    "the refusal does not name the index: {detail}"
                ),
                other => panic!("{impostor:?} was accepted: {other:?}"),
            }
        }
    }

    /// The same check must not reject the real thing, including the spelling
    /// DevCouncil's SQLAlchemy emits — quoted identifiers, different spacing.
    #[test]
    fn the_incumbents_spelling_of_the_index_is_accepted() {
        let conn = Connection::open_in_memory().expect("open");
        conn.execute_batch(schema::SCHEMA).expect("schema");
        conn.execute_batch(
            "DROP INDEX ux_task_leases_active;
             CREATE UNIQUE INDEX ux_task_leases_active
               ON task_leases (\"task_id\")
               WHERE status  ==  'active';",
        )
        .expect("plant the incumbent's spelling");
        Store::prepare(conn).expect("the incumbent's own index was refused");
    }

    /// A column the migration cannot add must surface as an error that names
    /// its table, and must leave the store unstamped: a store that cannot hold
    /// a column would otherwise open as current and fail later on first use.
    #[test]
    fn a_column_that_cannot_be_added_is_an_error_and_is_not_stamped() {
        let conn = Connection::open_in_memory().expect("open");
        conn.execute_batch(schema::SCHEMA).expect("schema");
        conn.execute_batch("DROP TABLE gaps; CREATE TABLE gaps (x INTEGER);")
            .expect("replace gaps with a table missing its primary key");
        let err = schema::migrate(&conn, SCHEMA_VERSION)
            .expect_err("a column that cannot be added was swallowed");
        assert!(
            err.contains("gaps"),
            "the error does not name the table: {err}"
        );
        let stamped: Option<i64> = conn
            .query_row("SELECT version FROM schema_version", [], |r| r.get(0))
            .optional()
            .expect("read version");
        assert_eq!(
            stamped, None,
            "a failed migration still stamped the version"
        );
    }

    /// A failed batch reports the statement that failed, not the rest of the
    /// batch: the schema DDL after it once reached the task board verbatim.
    #[test]
    fn a_failed_batch_names_only_the_statement_that_failed() {
        let conn = Connection::open_in_memory().expect("open");
        let tail = "-- a long explanation nobody asked to read\nCREATE TABLE later (x INTEGER);\n"
            .repeat(50);
        let err = conn
            .execute_batch(&format!(
                "CREATE TABLE t (a INTEGER);\nCREATE INDEX ix_t ON t (missing);\n{tail}"
            ))
            .expect_err("an index over a missing column was accepted");
        let shown = StoreError::Sql(err).to_string();
        assert_eq!(
            shown,
            "store error: no such column: missing in `CREATE INDEX ix_t ON t (missing)`"
        );

        let long = format!("SELECT {} FROM nowhere", "x, ".repeat(200));
        let excerpt = failing_statement(&long, 9_999);
        assert_eq!(excerpt.chars().count(), FAILING_STATEMENT_MAX_CHARS + 1);
        assert!(excerpt.ends_with('…'));
        assert_eq!(failing_statement("SELECT 1; SELECT 2", -1), "SELECT 1");
    }

    /// A task id nothing was planned under gets a routable answer rather than a
    /// widening written onto a row that does not exist.
    #[test]
    fn widening_an_unknown_task_reports_no_task() {
        let store = Store::open_in_memory().expect("open store");
        assert_eq!(
            store
                .set_agent_appended_planned_files("TASK-NOPE", "t", "[]", r#"["x"]"#)
                .expect("append"),
            ScopeWrite::NoTask
        );
        assert_eq!(
            store
                .set_agent_appended_symbols("TASK-NOPE", "t", "[]", r#"["foo"]"#)
                .expect("append symbols"),
            ScopeWrite::NoTask
        );
    }

    /// Planned symbols and agent-appended symbols stay separate and round-trip
    /// through workbench scope validation and lease-guarded CAS widening.
    #[test]
    fn planned_and_agent_appended_symbols_stay_separate() {
        let store = Store::open_in_memory().expect("open store");
        store.ensure_local_repository().expect("local repository");
        let req = format!(
            r#"{{"request_id":"sym-1","id":"TASK-SYM","expected_revision":0,"title":"Symbol task","status":"ready","repository_ids":["{repo}"],"primary_repository_id":"{repo}","scope":{{"planned_files":["src/a.rs"],"planned_symbols":["alpha::run"]}}}}"#,
            repo = workbench::LOCAL_REPOSITORY_ID
        );
        store
            .workbench_request("items.put", &req)
            .expect("put item with planned_symbols");

        let before = store.task("TASK-SYM").expect("task").expect("present");
        assert_eq!(before.planned_symbols_json, r#"["alpha::run"]"#);
        assert_eq!(before.agent_appended_symbols_json, "[]");

        let lease = store
            .acquire(&AcquireRequest {
                task_id: "TASK-SYM".to_string(),
                owner: "agent-1".to_string(),
                ttl_seconds: Some(60),
                ..Default::default()
            })
            .expect("acquire");

        // Wrong token is refused.
        assert!(matches!(
            store
                .set_agent_appended_symbols("TASK-SYM", "wrong-token", "[]", r#"["beta::helper"]"#)
                .expect("wrong token"),
            ScopeWrite::NotLeased(_)
        ));

        // Holder widens symbol scope.
        assert_eq!(
            store
                .set_agent_appended_symbols("TASK-SYM", &lease.token, "[]", r#"["beta::helper"]"#)
                .expect("append symbols"),
            ScopeWrite::Written
        );

        // Stale expected value returns current.
        assert_eq!(
            store
                .set_agent_appended_symbols("TASK-SYM", &lease.token, "[]", r#"["gamma"]"#)
                .expect("stale cas"),
            ScopeWrite::Stale {
                current: r#"["beta::helper"]"#.to_string()
            }
        );

        let after = store.task("TASK-SYM").expect("task").expect("present");
        assert_eq!(after.planned_symbols_json, r#"["alpha::run"]"#);
        assert_eq!(after.agent_appended_symbols_json, r#"["beta::helper"]"#);
    }

    /// A legacy read-only database whose `task_scope_appends` table lacks
    /// `planned_symbols_json` must still read cleanly and default both symbol
    /// lists to `"[]"`.
    #[test]
    fn legacy_readonly_store_without_symbol_column_defaults_to_empty() {
        let dir = std::env::temp_dir().join(format!(
            "dc_store_legacy_sym_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("state.sqlite");

        {
            let store = Store::open(&path).expect("open rw");
            plant_task(&store, "TASK-OLD", r#"["src/old.rs"]"#, "[]");
            // Recreate task_scope_appends without planned_symbols_json to simulate an older DB.
            store
                .connection()
                .execute_batch(
                    "DROP TABLE task_scope_appends;
                     CREATE TABLE task_scope_appends (
                         task_id VARCHAR NOT NULL,
                         planned_files_json VARCHAR NOT NULL DEFAULT '[]',
                         allowed_commands_json VARCHAR NOT NULL DEFAULT '[]',
                         expected_tests_json VARCHAR NOT NULL DEFAULT '[]',
                         PRIMARY KEY (task_id)
                     );",
                )
                .expect("downgrade task_scope_appends");
        }

        let ro = Store::open_readonly(&path).expect("open readonly");
        let task = ro.task("TASK-OLD").expect("read task").expect("present");
        assert_eq!(task.planned_symbols_json, "[]");
        assert_eq!(task.agent_appended_symbols_json, "[]");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
