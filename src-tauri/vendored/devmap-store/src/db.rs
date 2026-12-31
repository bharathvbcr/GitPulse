use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use crate::edge_index::GenerationEdges;
use devmap_analyze::model::*;
use devmap_analyze::DeadClusterScan;
use devmap_extract::model::*;
use devmap_extract::subprocess::GIT_HEAD_DEADLINE;
#[cfg(feature = "parse")]
use devmap_resolve::model::*;
use rusqlite::types::ToSql;
use rusqlite::{params_from_iter, Connection, Result};
use std::collections::{BTreeMap, BTreeSet};

mod breaking_cache;
mod clean;
#[cfg(any(test, feature = "test-hooks"))]
pub use clean::interruption;
pub use clean::EXPORTS_ON_REQUEST;
mod delta_reuse;
#[cfg(feature = "parse")]
pub(crate) use delta_reuse::{
    create_private_temp, encode_raw_deps_blob, encode_zst_bincode, sweep_orphaned_build_temps,
    unique_temp_path, STAGE2_DELTA_STATE_TEMP_PREFIX, STAGE2_UNRESOLVED_TEMP_PREFIX,
    STAGING_DB_PREFIX,
};
#[cfg(feature = "parse")]
pub use delta_reuse::{
    encode_resolver_snapshot_zst, encode_resolver_snapshot_zst_to_temp_file, encode_seam_state_zst,
    release_freed_heap_pages, serialize_delta_limits_json, serialize_delta_usage_json,
    store_names_its_resolver_snapshot,
};
pub use delta_reuse::{
    resolver_snapshot_sidecar_path, DeltaGenerationPersist, DeltaResolverPatchPersist,
    StreamedDeltaFileState, TempBlobFile, DELTA_RESOLVER_PATCH_COMPACT_THRESHOLD,
    RESOLVER_SNAPSHOT_SIDECAR_NAME,
};
mod generation;
pub use generation::{ResolverStamp, RESOLVER_NEWER_REASON};
mod integrity;
mod interned;
mod maintenance;
pub(crate) use maintenance::RETIRE_DEAD_LABELS;
mod migrate;
mod open;
mod pending;
mod query;
mod write;

/// A refusal this store raises itself — a future schema, a read-only file, a
/// NUL in a search query, a Python-era database handed to `--db` — carried in
/// `rusqlite::Error` so every `Result` in this module is one type.
///
/// `InvalidParameterName` carried these until 2026-09-07, and its `Display`
/// put "Invalid parameter name: " in front of every one of them — text about
/// a store, rendered as a complaint about a parameter. `ToSqlConversionFailure`
/// displays its boxed error bare (rusqlite 0.31 `error.rs`), so the reason is
/// the whole message.
#[derive(Debug)]
struct StoreRefusal(String);

impl std::fmt::Display for StoreRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StoreRefusal {}

/// Held while a connection opens and sets itself up: for a read-only
/// connection, its open and first read, the moment it maps the WAL index; for
/// a read-write one, the whole of `open_once`, through `enable_wal` and
/// `migrate`. Concurrent connections in one process setting the WAL index up
/// together livelocked on Windows: every one of them got SQLITE_PROTOCOL for
/// as long as they kept retrying (`concurrent_readers_cannot_enqueue_writer_work`
/// for readers, `concurrent_v19_openers_keep_pending_work_and_one_durable_identity`
/// for sixteen writers, which exhausted the 20 s retry deadline). Serialised,
/// the first sets it up and the rest find it ready. Other processes still
/// coordinate through SQLite's own locks, and everything after the open runs
/// concurrently.
///
/// There is one such lock per database file ([`connection_setup_for`]), not
/// one per process: the livelock is between connections setting up the same
/// file, and a setup can wait out [`Store::BUSY_TIMEOUT`] for another
/// process's lock on its file. Under a single process-wide lock that wait held
/// up every open of every other store in the process too, so a hook read
/// bounded to 400 ms on one lane took five seconds because an unrelated
/// store was busy. This map only hands the per-file locks out; it is held for
/// the lookup, never across a setup.
static CONNECTION_SETUP: std::sync::Mutex<
    Option<std::collections::HashMap<std::path::PathBuf, std::sync::Arc<std::sync::Mutex<()>>>>,
> = std::sync::Mutex::new(None);

/// The setup lock for the database file at `path` (see [`CONNECTION_SETUP`]).
/// Every spelling of one file maps to one lock.
pub(crate) fn connection_setup_for(path: &std::path::Path) -> std::sync::Arc<std::sync::Mutex<()>> {
    let key = connection_setup_key(path);
    let mut locks = CONNECTION_SETUP
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let locks = locks.get_or_insert_with(std::collections::HashMap::new);
    // Drop the locks no connection holds or waits for, so the map stays the
    // size of the opens in flight rather than of every store ever opened.
    locks.retain(|_, lock| std::sync::Arc::strong_count(lock) > 1);
    std::sync::Arc::clone(locks.entry(key).or_default())
}

/// The file's canonical path; for a file not yet created (a store being
/// created), its canonical directory and its name.
fn connection_setup_key(path: &std::path::Path) -> std::path::PathBuf {
    if let Ok(canonical) = path.canonicalize() {
        return canonical;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => {
            let parent = if parent.as_os_str().is_empty() {
                std::path::Path::new(".")
            } else {
                parent
            };
            parent
                .canonicalize()
                .map(|dir| dir.join(name))
                .unwrap_or_else(|_| path.to_path_buf())
        }
        _ => path.to_path_buf(),
    }
}

/// Whether some connection is inside its setup of the file at `path` now.
#[cfg(test)]
fn connection_setup_is_held_for(path: &std::path::Path) -> bool {
    let key = connection_setup_key(path);
    let lock = CONNECTION_SETUP
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .as_ref()
        .and_then(|locks| locks.get(&key).cloned());
    lock.is_some_and(|lock| matches!(lock.try_lock(), Err(std::sync::TryLockError::WouldBlock)))
}

/// The writer locks this process holds, by lock-file path, and the thread that
/// took each. An `flock` taken on a second descriptor conflicts with the
/// first even inside one process, so code that already holds a store's lock
/// and then opens that store (`devmap build` does) must not ask for it again;
/// [`Store::open`] consults this to tell its own caller's lock from a rival's.
static HELD_WRITER_LOCKS: std::sync::Mutex<
    Option<std::collections::HashMap<std::path::PathBuf, std::thread::ThreadId>>,
> = std::sync::Mutex::new(None);

fn held_writer_locks() -> std::sync::MutexGuard<
    'static,
    Option<std::collections::HashMap<std::path::PathBuf, std::thread::ThreadId>>,
> {
    HELD_WRITER_LOCKS
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

pub(crate) fn refusal(message: impl Into<String>) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(StoreRefusal(message.into())))
}

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    static GENERATION_READ_PAUSE: std::cell::Cell<Option<fn()>> = const { std::cell::Cell::new(None) };
}

/// Pause after a generation existence check has passed and before the select
/// that reads that generation.
///
/// `#[cfg(test)]` items are not compiled into the library that `tests/*.rs`
/// and `devmap-query`'s tests link, so the seam is compiled under the
/// `test-hooks` cargo feature as well (this crate's own unit tests get it from
/// `cfg(test)`). A build without either has neither this function nor the
/// thread-local read in the production snapshot path, and a hook that panics
/// cannot poison a release `Store`. A test sets it to commit a prune from a
/// second connection at that one point. The hook is thread-local and runs on
/// the reading thread. Dev-dependents enable the feature in their
/// `[dev-dependencies]`; resolver 3 keeps it out of non-test builds.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn set_generation_read_pause(hook: Option<fn()>) {
    GENERATION_READ_PAUSE.with(|slot| slot.set(hook));
}

#[cfg(any(test, feature = "test-hooks"))]
fn fire_generation_read_pause() {
    GENERATION_READ_PAUSE.with(|slot| {
        if let Some(hook) = slot.get() {
            hook();
        }
    });
}

#[cfg(not(any(test, feature = "test-hooks")))]
#[inline(always)]
fn fire_generation_read_pause() {}

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    static SQL_STMT_COUNTING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static SQL_STMT_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-hooks"))]
unsafe extern "C" fn trace_sql_stmt_callback(
    trace_event: std::os::raw::c_uint,
    _ctx: *mut std::os::raw::c_void,
    _p: *mut std::os::raw::c_void,
    _x: *mut std::os::raw::c_void,
) -> std::os::raw::c_int {
    if trace_event == rusqlite::ffi::SQLITE_TRACE_STMT {
        SQL_STMT_COUNTING.with(|active| {
            if active.get() {
                SQL_STMT_COUNT.with(|count| count.set(count.get().saturating_add(1)));
            }
        });
    }
    0
}

#[cfg(any(test, feature = "test-hooks"))]
pub(super) fn install_sql_statement_tracer(conn: &Connection) {
    // SAFETY: `conn.handle()` is a valid sqlite3* for the lifetime of `conn`,
    // and `trace_sql_stmt_callback` is a stateless extern "C" function pointer
    // that only touches thread-local cells.
    unsafe {
        rusqlite::ffi::sqlite3_trace_v2(
            conn.handle(),
            rusqlite::ffi::SQLITE_TRACE_STMT,
            Some(trace_sql_stmt_callback),
            std::ptr::null_mut(),
        );
    }
}

#[cfg(not(any(test, feature = "test-hooks")))]
#[inline(always)]
pub(super) fn install_sql_statement_tracer(_conn: &Connection) {}

/// Runs `f` and returns `(output, sql_statement_count)` for every SQLite
/// statement executed by any [`Store`] connection on the current thread.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn count_sql_statements<T>(f: impl FnOnce() -> T) -> (T, usize) {
    struct ResetGuard {
        prev_active: bool,
        prev_count: usize,
    }
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            SQL_STMT_COUNTING.with(|active| active.set(self.prev_active));
            SQL_STMT_COUNT.with(|count| count.set(self.prev_count));
        }
    }
    let prev_active = SQL_STMT_COUNTING.with(|active| active.replace(true));
    let prev_count = SQL_STMT_COUNT.with(|count| count.replace(0));
    let _guard = ResetGuard {
        prev_active,
        prev_count,
    };
    let output = f();
    let executed = SQL_STMT_COUNT.with(|count| count.get());
    (output, executed)
}

/// Counts of heavy store reads performed on the current thread inside
/// [`count_query_reads`].
#[cfg(any(test, feature = "test-hooks"))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct QueryReadCounts {
    pub extraction_json_decodes: usize,
    pub scoped_attribution_rows_scanned: usize,
}

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    static QUERY_READ_COUNTING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static EXTRACTION_JSON_DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static SCOPED_ATTR_ROWS_SCANNED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-hooks"))]
pub(super) fn record_extraction_json_decodes(n: usize) {
    QUERY_READ_COUNTING.with(|active| {
        if active.get() {
            EXTRACTION_JSON_DECODES.with(|count| count.set(count.get().saturating_add(n)));
        }
    });
}

#[cfg(not(any(test, feature = "test-hooks")))]
#[inline(always)]
pub(super) fn record_extraction_json_decodes(_n: usize) {}

#[cfg(any(test, feature = "test-hooks"))]
pub(super) fn record_scoped_attribution_row_scan() {
    QUERY_READ_COUNTING.with(|active| {
        if active.get() {
            SCOPED_ATTR_ROWS_SCANNED.with(|count| count.set(count.get().saturating_add(1)));
        }
    });
}

#[cfg(not(any(test, feature = "test-hooks")))]
#[inline(always)]
pub(super) fn record_scoped_attribution_row_scan() {}

/// Runs `f` and returns `(output, QueryReadCounts)` counting decoded
/// `extraction_json` blobs and attribution buckets read out of
/// `attribution_chunks` on the current thread.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn count_query_reads<T>(f: impl FnOnce() -> T) -> (T, QueryReadCounts) {
    struct ResetGuard {
        prev_active: bool,
        prev_extractions: usize,
        prev_scoped_rows: usize,
    }
    impl Drop for ResetGuard {
        fn drop(&mut self) {
            QUERY_READ_COUNTING.with(|active| active.set(self.prev_active));
            EXTRACTION_JSON_DECODES.with(|count| count.set(self.prev_extractions));
            SCOPED_ATTR_ROWS_SCANNED.with(|count| count.set(self.prev_scoped_rows));
        }
    }
    let prev_active = QUERY_READ_COUNTING.with(|active| active.replace(true));
    let prev_extractions = EXTRACTION_JSON_DECODES.with(|count| count.replace(0));
    let prev_scoped_rows = SCOPED_ATTR_ROWS_SCANNED.with(|count| count.replace(0));
    let _guard = ResetGuard {
        prev_active,
        prev_extractions,
        prev_scoped_rows,
    };
    let output = f();
    let counts = QueryReadCounts {
        extraction_json_decodes: EXTRACTION_JSON_DECODES.with(|count| count.get()),
        scoped_attribution_rows_scanned: SCOPED_ATTR_ROWS_SCANNED.with(|count| count.get()),
    };
    (output, counts)
}

/// Lightweight symbol metadata streamed from `payload_nodes` for budgeted
/// semantic snapshots without decoding `file_payloads.extraction_json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSnapshotSymbol {
    pub name: String,
    pub qualified_name: String,
    pub kind: String,
    pub is_exported: bool,
}

/// One file's metadata and symbols streamed from `file_rows`, `paths`,
/// `file_payloads`, and `payload_nodes` in `ORDER BY p.path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSnapshotFile {
    pub file_path: String,
    pub language: String,
    /// Populated only when `language == "c"` so callers avoid decoding
    /// `engine_json` for other languages.
    pub engine_json: Option<String>,
    pub symbols: Vec<StoredSnapshotSymbol>,
}

/// What a reader is told about a damaged full-text index, and what to do.
///
/// Two causes produce the same symptom, and the remedy differs, so both are
/// named. Damage in `nodes_fts` is what `devmap repair --fts` rebuilds. But a
/// long-lived reader whose SQLite locks were stripped (fixed in 7cdd0249, still
/// true of any process started before it) sees a store that looks corrupt while
/// a fresh process reads the same file cleanly — and no repair reaches that
/// process's view.
fn fts_damage_reason(what: &str) -> String {
    format!(
        "{what}; rebuild the full-text index with `devmap repair --fts`. If a fresh \
         `devmap status` on this store reports it healthy, this process's view of the \
         store is stale rather than the index damaged: restart it. If the repair \
         itself fails with \"malformed\", the database file is damaged: move or delete \
         it and run `devmap build` to rebuild it from source"
    )
}

/// Name a corrupt read of the full-text index as that, not as a damaged database.
///
/// Applied only to statements that read `nodes_fts`, so a genuinely corrupt
/// symbol table is never sent to a repair that cannot touch it. Every other
/// error passes through unchanged.
fn fts_failure(error: rusqlite::Error) -> rusqlite::Error {
    if error.sqlite_error_code() != Some(rusqlite::ErrorCode::DatabaseCorrupt) {
        return error;
    }
    let message = fts_damage_reason(&format!(
        "the full-text index (`nodes_fts`) could not be read: {error}"
    ));
    rusqlite::Error::ToSqlConversionFailure(Box::new(FtsDamage {
        message,
        source: error,
    }))
}

/// A corrupt read of the full-text index, worded for the reader and still
/// carrying the SQLite error that caused it.
///
/// This used to be a bare [`StoreRefusal`], whose text no caller could tell
/// from any other refusal: a server holding a stale handle saw the repair text
/// and had no way to know the connection, not the index, was at fault.
/// [`Store::sqlite_error_is_corrupt`] recognises it, so one predicate answers
/// for every read.
#[derive(Debug)]
pub(crate) struct FtsDamage {
    message: String,
    source: rusqlite::Error,
}

impl std::fmt::Display for FtsDamage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FtsDamage {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

/// Typed refusal when a store's stamped schema is not this binary's.
///
/// Carried inside `rusqlite::Error::ToSqlConversionFailure` so existing
/// `Result` signatures stay one type, but callers can downcast instead of
/// matching substrings of the Display text.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct UnsupportedSchema {
    pub found: i32,
    pub expected: i32,
    pub index_state: crate::IndexState,
    pub recovery_action: crate::RecoveryAction,
    message: String,
}

impl UnsupportedSchema {
    fn new(store: &str, found: i32) -> Self {
        let expected = CURRENT_SCHEMA_VERSION;
        let recovery_action = if found > expected {
            crate::RecoveryAction::upgrade_devmap(found, expected)
        } else if (1..=PYTHON_INDEX_SCHEMA_VERSION).contains(&found) {
            crate::RecoveryAction::replace_legacy_python_store(found)
        } else if SKIPPED_SCHEMA_VERSIONS.contains(&found) {
            crate::RecoveryAction::replace_unreleased_store(found)
        } else {
            crate::RecoveryAction::migrate_store(found, expected)
        };
        let message = format!(
            "devmap store {store}: schema version {found} is not supported by this binary \
             (schema {expected}); {}",
            recovery_action.summary
        );
        Self {
            found,
            expected,
            index_state: crate::IndexState::SchemaMismatch,
            recovery_action,
            message,
        }
    }
}

impl std::fmt::Display for UnsupportedSchema {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for UnsupportedSchema {}

fn unsupported_schema_error(store: &str, found: i32) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(UnsupportedSchema::new(store, found)))
}

/// Typed refusal to upgrade a store whose disk has no room for it, so that a
/// caller does not answer it with another large write to the same disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoRoomForUpgrade {
    /// Free bytes asked for.
    pub needed: u64,
    /// Free bytes there were.
    pub free: u64,
    message: String,
}

impl NoRoomForUpgrade {
    /// The refusal of `store`, found at schema `found`.
    pub fn new(store: &str, found: i32, needed: u64, free: u64) -> Self {
        Self {
            needed,
            free,
            message: format!(
                "devmap store {store} is at schema {found}, and upgrading it to schema \
                 {CURRENT_SCHEMA_VERSION} asks for {} MiB of free space on its disk; {} MiB \
                 are free. The store was not upgraded; make room and run `devmap build` again",
                needed.div_ceil(1 << 20),
                free >> 20
            ),
        }
    }
}

impl std::fmt::Display for NoRoomForUpgrade {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for NoRoomForUpgrade {}

/// Typed refusal when one or more declared indexes are missing from a store.
///
/// Carried inside `rusqlite::Error::ToSqlConversionFailure` so existing
/// `Result` signatures stay one type, while callers can downcast instead of
/// matching substrings of the Display text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingDeclaredIndexes {
    pub indexes: Vec<String>,
    message: String,
}

impl MissingDeclaredIndexes {
    fn new(indexes: Vec<String>) -> Self {
        let message = if indexes.len() == 1 {
            format!(
                "required index {} is missing; the store would answer correctly and scan for \
                 every answer — run `devmap build` to recreate missing indexes",
                indexes[0]
            )
        } else {
            format!(
                "required indexes {} are missing; the store would answer correctly and scan for \
                 every answer — run `devmap build` to recreate missing indexes",
                indexes.join(", ")
            )
        };
        Self { indexes, message }
    }
}

impl std::fmt::Display for MissingDeclaredIndexes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MissingDeclaredIndexes {}

fn missing_declared_indexes_error(indexes: Vec<String>) -> rusqlite::Error {
    rusqlite::Error::ToSqlConversionFailure(Box::new(MissingDeclaredIndexes::new(indexes)))
}

/// The head a build or drain stamps when `git rev-parse HEAD` cannot be read.
///
/// The one spelling of it: `devmap build`, the daemon's drain, the manifest and
/// export fallbacks write it, and the status surfaces compare against it.
/// `latest_generation_head_sha` returns it verbatim rather than as "never built".
pub const UNAVAILABLE_HEAD: &str = "unavailable";

/// Shared by [`Store::save_generation_timed`] and [`Store::restamp_latest_head`].
/// A stamp is provenance, not a git-object proof: `"unavailable"` and `"unknown"`
/// are valid, which is what the CLI writes when `rev-parse` fails.
fn validate_head_sha(head_sha: &str) -> Result<()> {
    if head_sha.is_empty() || head_sha.len() > 128 || head_sha.chars().any(char::is_whitespace) {
        return Err(refusal(
            "head_sha must be non-empty, whitespace-free, and at most 128 characters",
        ));
    }
    Ok(())
}

use crate::coverage::{CoverageGaps, DiscoveryRefusal};
use crate::schema::{CURRENT_SCHEMA_VERSION, PYTHON_INDEX_SCHEMA_VERSION, SKIPPED_SCHEMA_VERSIONS};

/// Failed drain attempts after which a pending path stops being retried.
///
/// Public because the queue's hygiene is now a cross-crate contract: the daemon
/// bumps it, `devmap build` and `devmap repair --pending` drop rows that reach
/// it, and `status` names them. A test that asserts quarantine behaviour has to
/// be able to say what quarantined means without copying the number.
pub const MAX_PENDING_ATTEMPTS: u32 = 5;

/// `git rev-parse HEAD` through the kernel's one bounded runner.
///
/// This was the first bounded git call in the kernel — drain threads, kill at
/// [`GIT_HEAD_DEADLINE`] — written here because a hung git (network mount,
/// wedged hook) stalled every drain batch and CLI status behind it. Two more
/// runners grew beside it in `devmap-query`, one of them unbounded, and three
/// runners is how three disciplines drift; `devmap_extract::subprocess` is
/// the one now and this is a caller of it. What stays here is the contract:
/// `current_git_head`'s callers treat an unavailable head as "unavailable",
/// so a stalled git degrades honestly instead of wedging the daemon, and a
/// head that is not a hex identity is refused rather than stored.
fn run_git_head_with_deadline(program: &str, root: &Path) -> anyhow::Result<String> {
    use devmap_extract::subprocess::{git_with_program, run_bounded, Bounds, Failure};

    let mut command = git_with_program(std::ffi::OsStr::new(program), root, ["rev-parse", "HEAD"])
        .map_err(|failure| anyhow::anyhow!("{failure}"))?;
    let bounds = Bounds {
        deadline: GIT_HEAD_DEADLINE,
        stdout_cap: 4096,
        stderr_cap: 4096,
    };
    let captured = run_bounded(&mut command, bounds).map_err(|failure| match failure {
        Failure::Deadline { .. } => anyhow::anyhow!(
            "{program} rev-parse HEAD exceeded {GIT_HEAD_DEADLINE:?} and was killed"
        ),
        other => anyhow::anyhow!("{other}"),
    })?;
    if !captured.status.success() {
        anyhow::bail!(
            "git rev-parse HEAD failed for {:?}: {}",
            root,
            captured.stderr_trimmed()
        );
    }
    let head = captured.stdout_lossy().trim().to_string();
    if !(7..=64).contains(&head.len()) || !head.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        anyhow::bail!("git returned an invalid HEAD identity for {:?}", root);
    }
    Ok(head)
}

pub fn current_git_head(root: &Path) -> anyhow::Result<String> {
    run_git_head_with_deadline("git", root)
}

/// Default base-branch refs retained as pinned baseline generations when
/// pruning after a build.
const DEFAULT_BASELINE_REFS: &[&str] = &["origin/main", "main", "origin/master", "master"];

/// Resolve commit SHAs for common base branches (`origin/main`, `main`,
/// `origin/master`, `master`) in `root`, deduplicated and bounded by
/// [`crate::schema::MAX_PINNED_BASELINE_GENERATIONS`].
///
/// Best-effort: returns an empty list when `root` is not a git repository or
/// none of the refs exist, so non-git fixtures and offline builds are never
/// slowed down or failed.
pub fn resolve_base_branch_head_shas(root: &Path) -> Vec<String> {
    use devmap_extract::subprocess::{git, run_bounded, Bounds};

    let mut shas = Vec::new();
    for rev in DEFAULT_BASELINE_REFS {
        if shas.len() >= crate::schema::MAX_PINNED_BASELINE_GENERATIONS {
            break;
        }
        let Ok(mut command) = git(root, ["rev-parse", "--verify", "--quiet", rev]) else {
            continue;
        };
        let bounds = Bounds {
            deadline: GIT_HEAD_DEADLINE,
            stdout_cap: 4096,
            stderr_cap: 4096,
        };
        let Ok(captured) = run_bounded(&mut command, bounds) else {
            continue;
        };
        if !captured.status.success() {
            continue;
        }
        let sha = captured.stdout_lossy().trim().to_string();
        if (7..=64).contains(&sha.len())
            && sha.bytes().all(|b| b.is_ascii_hexdigit())
            && !shas.contains(&sha)
        {
            shas.push(sha);
        }
    }
    shas
}

/// Whether a pending-queue entry is a control token rather than a path.
///
/// The daemon's git-HEAD sentinel is `"\0devmap:git-head-changed"`. A leading
/// NUL cannot begin a real filesystem path, which makes the namespace safe, and
/// it lets the store recognise the token without depending on `devmap-serve` —
/// which depends on *this* crate, so the reverse edge cannot exist. Control
/// tokens are never path-normalised, never structurally reconciled, and are
/// retired by a full build like any other superseded work.
fn is_control_token(entry: &str) -> bool {
    entry.starts_with('\0')
}

/// What [`canonical_pending_entry`] could establish about a raw queue entry.
///
/// Four states, not two. "Outside the repository" is a positive claim that
/// costs the row its place in the queue, and it must not be the answer given
/// when the containment test itself could not run.
///
/// [`ControlToken`] is separate from [`Canonical`] so that `Canonical` means
/// "a repo-relative *path*" and nothing else. It used to be folded into
/// `Canonical`, which read as a harmless spelling detail right up until a
/// caller did the obvious thing and applied a path test to the result: the K7
/// build-cache check in [`Store::enqueue_pending_paths_under_root`] asked the
/// OS about `root.join("\0devmap:git-head-changed")`, a path string cannot
/// carry an interior NUL, and the resulting `Unreadable` verdict refused the
/// daemon's git-HEAD sentinel at the door. A branch is now required of every
/// caller, so the next path-shaped check cannot swallow a control token in
/// silence.
///
/// [`ControlToken`]: PendingEntry::ControlToken
/// [`Canonical`]: PendingEntry::Canonical
enum PendingEntry {
    /// The canonical repo-relative spelling of a path.
    Canonical(String),
    /// A control token, verbatim: see [`is_control_token`]. Not a path, so no
    /// path test may be applied to it.
    ControlToken(String),
    /// Structurally outside the repository: no retry can change this.
    Outside,
    /// Containment is unknown because `root.canonicalize()` failed — a symlink
    /// loop, a parent that lost `+x`, a stale handle on a network mount. The
    /// caller must not treat this as either answer.
    Undecidable(std::io::Error),
}

/// The canonical pending-queue spelling of `raw` relative to `root`.
///
/// Canonical means: repo-relative, forward slashes, no `.` or `..` components,
/// and `"."` for the root itself. Both queue producers now go through this, so
/// the watcher's absolute paths and the reconcile sweep's relative ones become
/// the same row instead of two rows for one file — see
/// [`Store::enqueue_pending_paths_under_root`].
fn canonical_pending_entry(root: &Path, raw: &str) -> PendingEntry {
    if is_control_token(raw) {
        return PendingEntry::ControlToken(raw.to_string());
    }
    // Let Path parse platform separators. Replacing backslashes corrupts both
    // legal Unix filenames and Windows canonical \\?\ prefixes.
    let candidate = Path::new(raw);

    let relative = if candidate.is_absolute() {
        // Compare against the canonical root as well: a symlinked temp
        // directory, or a `.`-rooted daemon, makes the lexical prefix test
        // fail on paths that are genuinely inside the tree.
        match candidate.strip_prefix(root) {
            Ok(stripped) => stripped.to_path_buf(),
            Err(_) => match root.canonicalize() {
                Ok(canonical) => match candidate.strip_prefix(&canonical) {
                    Ok(stripped) => stripped.to_path_buf(),
                    Err(_) => return PendingEntry::Outside,
                },
                // The rescue itself failed, so nothing here has established
                // where the entry lives. `.ok()` used to collapse this into
                // `None`, which the reconcile sweep deletes as a row that
                // escapes the root: a definite verdict from a check that never
                // ran, and the row is gone.
                Err(error) => return PendingEntry::Undecidable(error),
            },
        }
    } else {
        candidate.to_path_buf()
    };

    let mut parts: Vec<String> = Vec::new();
    for component in relative.components() {
        match component {
            std::path::Component::Normal(part) => match part.to_str() {
                Some(text) => parts.push(text.to_string()),
                None => return PendingEntry::Outside,
            },
            std::path::Component::CurDir => {}
            // `..` can only ever climb out of the root from a relative entry,
            // and an absolute entry that needed it was already refused above.
            std::path::Component::ParentDir => return PendingEntry::Outside,
            std::path::Component::RootDir | std::path::Component::Prefix(_) => {
                return PendingEntry::Outside
            }
        }
    }
    PendingEntry::Canonical(if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    })
}

/// Whether a canonical pending entry can ever be processed, and why not.
///
/// `Err(reason)` means no number of retries will help — see
/// [`Store::reconcile_pending_paths`] for what that cost in practice.
fn classify_pending_entry(
    root: &Path,
    canonical: &str,
    indexed: &BTreeSet<String>,
    caches: &mut devmap_extract::CacheDirectoryCache,
) -> std::result::Result<(), String> {
    if canonical == "." {
        // The root itself: a whole-tree rescan the drain expands.
        return Ok(());
    }
    // K7: a path inside a tagged build cache is not source and never will be.
    // Discovery no longer walks these directories, so a queued row naming one
    // can only ever fail — and 47,000 of them were queued from two cargo output
    // trees on this repository before discovery learned to skip them.
    match caches.tagged_ancestor(root, canonical) {
        devmap_extract::CacheVerdict::Inside(cache) => {
            return Err(format!(
                "inside {cache}, a build cache marked with CACHEDIR.TAG"
            ));
        }
        // `canonical_pending_entry` is supposed to have made this repo-relative
        // already, so reaching here means the row was written by something that
        // bypassed it. Unprocessable either way — and now it says which rule the
        // path broke instead of being waved through as "not a build cache".
        devmap_extract::CacheVerdict::NotRepoRelative(why) => {
            return Err(format!("{why}, so it names nothing inside the repository"));
        }
        devmap_extract::CacheVerdict::Unreadable { .. } => {
            // This classifier only deletes definitively unprocessable work.
            // Keep an unexamined path pending, just as for an undecidable
            // source stat below. Admission and extraction still refuse the
            // unsafe marker; retaining the row cannot authorize a read.
            return Ok(());
        }
        devmap_extract::CacheVerdict::Outside => {}
    }
    let absolute = root.join(canonical);
    // What this path is, asked at the one owner the *cold walk* asks
    // (`devmap_extract::candidate_kind`). This used to be a second, stricter
    // rule spelled out locally: `symlink_metadata` plus "anything that is
    // neither a plain file nor a plain directory is garbage", which refused
    // every symlink — including the in-repository ones the cold walk indexes.
    // A cold build then indexed `src/util.py -> shared/util.py` and the next
    // drain of that path deleted the queued edit as unprocessable, leaving the
    // stored extraction stale while `status` reported fresh.
    match devmap_extract::candidate_kind(root, &absolute) {
        // The whole-subtree rescan the drain expands.
        devmap_extract::CandidateKind::Directory => Ok(()),
        // An over-limit source is processable, in one attempt: the drain drops
        // its rows and lists it as over the limit, which is the state a cold
        // build of the tree reaches. Dropping the queue row here instead left a
        // file that grew past the limit with its stale rows in the graph and
        // its verdict missing from the inventory `status` compares.
        devmap_extract::CandidateKind::File { .. } => {
            if !devmap_extract::is_indexable_source(canonical) {
                return Err(devmap_extract::DiscoverySkipReason::NonSource.to_string());
            }
            Ok(())
        }
        // The walk never descends a link, so the files under the target are
        // indexed under their real names and only under those. Expanding this
        // row would put the same bytes in the graph twice, under a second path
        // no cold build ever produces.
        devmap_extract::CandidateKind::LinkedDirectory => Err(
            "a symlink to a directory, which discovery never descends; the files under it \
             are queued under their own names"
                .to_string(),
        ),
        // As for a refused path below: work only while the graph has rows for it.
        devmap_extract::CandidateKind::NotUnderThisName => {
            if still_claimed(canonical, indexed) {
                Ok(())
            } else {
                Err(
                    "reached through a linked directory, which discovery never descends; a file \
                     in the repository is queued under its own name"
                        .to_string(),
                )
            }
        }
        // A socket, fifo or device. Never a source this build reads.
        devmap_extract::CandidateKind::Other => Err("not a regular file or directory".to_string()),
        // Refused by discovery — a link out of the repository, or one whose
        // target will not resolve to say either way. A `devmap build` writes no
        // rows for it, so there is work here only while the graph still claims
        // one: the drain has to remove it, exactly as a full build's output
        // would. With nothing claimed, the row is garbage and is dropped with
        // discovery's own wording rather than a file-type complaint that sends
        // the reader looking for a socket.
        devmap_extract::CandidateKind::Refused(reason) => {
            if still_claimed(canonical, indexed) {
                Ok(())
            } else {
                Err(reason.to_string())
            }
        }
        devmap_extract::CandidateKind::Absent => {
            // Absent. This is a deletion the drain must process only if the
            // graph still claims the path — or claims something beneath it,
            // which is how a removed directory reaches its indexed children.
            if still_claimed(canonical, indexed) {
                Ok(())
            } else {
                Err("no longer exists under the root and is not in the stored graph".to_string())
            }
        }
        // The stat could not run: ELOOP from a symlink loop in a parent,
        // EACCES from a parent that lost `+x`, EIO or ESTALE from a network
        // mount. None of those is evidence that the file is gone, and this
        // branch's verdict *deletes the row*. Every error used to land here
        // and be read as absence, so a stat that could not run silently
        // discarded queued work while `status` went on reporting fresh.
        //
        // Keep it. A transient failure is retried, and a path that keeps
        // failing is quarantined after `MAX_PENDING_ATTEMPTS`, which is a
        // visible state an operator can act on.
        devmap_extract::CandidateKind::Undecidable(_) => Ok(()),
    }
}

/// Does the stored graph still assert this path, or anything beneath it?
///
/// A removed directory reaches its indexed children through the prefix scan;
/// without it the drain would drop the row and leave the graph describing files
/// that are gone.
fn still_claimed(canonical: &str, indexed: &BTreeSet<String>) -> bool {
    if indexed.contains(canonical) {
        return true;
    }
    let prefix = format!("{canonical}/");
    indexed
        .range(prefix.clone()..)
        .next()
        .is_some_and(|entry| entry.starts_with(&prefix))
}

/// What [`Store::enqueue_pending_paths_under_root`] accepted and refused.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PendingEnqueueReport {
    /// Canonical entries actually queued, deduplicated and sorted.
    pub enqueued: Vec<String>,
    /// `(raw entry, why)` for entries refused as outside the repository. A
    /// refusal is reported rather than dropped: a watcher emitting paths from
    /// outside the tree is a bug in the watcher, and silently swallowing them
    /// is how it stays one.
    pub refused: Vec<(String, String)>,
}

/// What [`Store::convert_page_size`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageSizeConversion {
    pub before: i64,
    pub after: i64,
    /// False when the store was already at the target — reported rather than
    /// inferred from `before == after`, so "already correct" and "rewritten to
    /// the same value" stay distinguishable.
    pub converted: bool,
}

/// What [`Store::reconcile_pending_paths`] found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PendingReconcile {
    /// `(path, why)` for rows deleted as structurally unprocessable.
    pub dropped: Vec<(String, String)>,
    /// `(old spelling, canonical spelling)` for rows normalised in place.
    pub rewritten: Vec<(String, String)>,
    /// Rows left queued because they still name real work.
    pub retained: usize,
}

/// What a committed build proved about the pending queue.
///
/// The distinction is the fix for K1(e2): "which paths did this build write"
/// and "what did this build read" are different questions, and only the second
/// can retire a row that names a directory.
#[derive(Debug, Clone, Copy)]
pub enum PendingSupersede<'a> {
    /// A build with no `--affected` narrowing: it walked the whole tree, so it
    /// answered every request through the durable watermark captured before
    /// reading source. Wall-clock adjustments cannot move this boundary.
    WholeTreeThrough(&'a PendingWatermark),
    /// A narrowed build: it read only the paths it was handed, so only those
    /// rows are answered.
    IndexedPathsThrough(&'a [String], &'a PendingWatermark),
}

/// A position in one store's durable event stream, never a wall-clock time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingWatermark {
    epoch: String,
    revision: i64,
}

impl PendingWatermark {
    /// The store's per-creation epoch: 32 lowercase hex characters minted once
    /// when the store is created. A store deleted and rebuilt gets a new one,
    /// so it tells two stores apart that share a generation id and `HEAD`.
    pub fn epoch(&self) -> &str {
        &self.epoch
    }
}

/// One pending row claimed for a drain attempt.
///
/// `queued_at` is diagnostic only. The store epoch and monotonic revision
/// distinguish re-enqueues even on equal or backwards wall-clock ticks.
#[derive(Debug, Clone, PartialEq)]
pub struct PendingClaim {
    pub path: String,
    pub queued_at: f64,
    watermark: PendingWatermark,
}

#[cfg(test)]
#[path = "db/tests/agentic_queue_regressions.rs"]
mod agentic_queue_regressions;

thread_local! {
    /// The cancel flag of the lazy source-freshness walk running on this
    /// thread, if one is. See [`WalkCancelScope`].
    static WALK_CANCEL: std::cell::RefCell<Option<std::sync::Arc<std::sync::atomic::AtomicBool>>> =
        const { std::cell::RefCell::new(None) };
}

/// While alive, [`lock_conn`] on this thread stops waiting for the connection
/// once the flag is set, and fails as a cancelled walk does.
///
/// A lazy walk's reads wait for the connection behind whoever holds it (a
/// writer, another query). The querying thread joins the walk, so a wait that
/// ignored the cancel would carry the query past its budget. Only the walk's
/// thread enters this scope, and only around its source reads; every other
/// caller of `lock_conn` waits as before, and so does the repair after a walk
/// panic, which runs outside the scope.
pub(crate) struct WalkCancelScope;

impl WalkCancelScope {
    pub(crate) fn enter(cancel: std::sync::Arc<std::sync::atomic::AtomicBool>) -> Self {
        WALK_CANCEL.with(|slot| *slot.borrow_mut() = Some(cancel));
        Self
    }
}

impl Drop for WalkCancelScope {
    fn drop(&mut self) {
        WALK_CANCEL.with(|slot| *slot.borrow_mut() = None);
    }
}

/// Waits for the connection. Without a [`WalkCancelScope`] on this thread that is
/// a plain blocking lock. Inside one it polls `try_lock` every millisecond and
/// returns `None` once the cancel is set. The result is the `lock` result, so a
/// poisoned mutex hands back its guard in the error.
fn wait_conn(
    mutex: &Mutex<Connection>,
) -> Option<std::sync::LockResult<MutexGuard<'_, Connection>>> {
    // `try_with`: a thread tearing down its locals has no scope to consult.
    let cancel = WALK_CANCEL
        .try_with(|slot| slot.borrow().clone())
        .ok()
        .flatten();
    let Some(cancel) = cancel else {
        return Some(mutex.lock());
    };
    loop {
        match mutex.try_lock() {
            Ok(guard) => return Some(Ok(guard)),
            Err(std::sync::TryLockError::Poisoned(poisoned)) => return Some(Err(poisoned)),
            Err(std::sync::TryLockError::WouldBlock) => {
                if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    return None;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }
}

/// Fail closed: poisoned mutex is an error, never a panic.
///
/// A cancel-aware wait (the lazy walk's thread, see [`WalkCancelScope`]) polls
/// every millisecond rather than queueing on the mutex, so on a busy store it
/// can lose the connection to blocking lockers again and again until its cancel
/// fires. It then ends as a cancelled walk, and the query answers null with the
/// reason. That fails safe, and is accepted: the walk is an optional upgrade of
/// the answer, never a condition of it.
fn lock_conn(
    mutex: &Mutex<Connection>,
) -> std::result::Result<MutexGuard<'_, Connection>, rusqlite::Error> {
    match wait_conn(mutex) {
        Some(Ok(guard)) => Ok(guard),
        Some(Err(_)) => Err(refusal(
            "store mutex poisoned — refusing to continue (fail-closed)",
        )),
        None => Err(rusqlite::Error::ToSqlConversionFailure(Box::new(
            devmap_extract::BuildCancelled,
        ))),
    }
}

/// What a read-only open is asked for: the memory its connection may use for
/// SQLite's page cache and file mapping, and whether it may open a store whose
/// full-text index alone is damaged.
///
/// A named record rather than loose arguments so the open path and a benchmark
/// that compares settings share one definition. See
/// `devmap-serve/examples/mcp_reader_memory_bench.rs` for the comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReaderMemory {
    /// SQLite `cache_size`, in KiB.
    pub cache_kib: u32,
    /// SQLite `mmap_size`, in bytes; 0 reads through the page cache only.
    pub mmap_bytes: u64,
    /// Open a store whose only damage is in its full-text index (`nodes_fts`
    /// and its shadow tables) instead of refusing it. The `Store` records the
    /// damage ([`Store::full_text_damage`]) and every search refuses with the
    /// typed full-text error; everything that does not read the index answers.
    /// Damage that is not provably confined to the index is still refused.
    /// `false` is the strict open every other caller gets.
    pub tolerate_full_text_damage: bool,
}

impl ReaderMemory {
    /// What every read-only connection uses.
    pub const CURRENT: Self = Self {
        cache_kib: (-Store::CACHE_SIZE_KIB) as u32,
        mmap_bytes: 0,
        tolerate_full_text_damage: false,
    };

    /// These settings, opening a store with a damaged full-text index degraded.
    pub const fn tolerating_full_text_damage(self) -> Self {
        Self {
            tolerate_full_text_damage: true,
            ..self
        }
    }
}

type CachedDocstrings = (
    u32,
    std::sync::Arc<std::collections::HashMap<String, String>>,
);

pub struct Store {
    conn: Mutex<Connection>,
    /// The file this store was opened from, when it has one.
    ///
    /// Remembered solely so [`Store::lock_writer`] can find the sibling
    /// `.writer.lock`. `None` for an in-memory store, which no other process
    /// can reach and therefore has nothing to serialise against.
    db_path: Option<std::path::PathBuf>,
    /// Whether this process can write the store at all.
    ///
    /// A store on a read-only mount, in a CI cache restored without write
    /// bits, or `chmod 444`'d by an operator is an ordinary store that can be
    /// *read*. SQLite opens such a file read-only without complaint and only
    /// fails at the first write — which, before this flag existed, was a
    /// header rewrite in [`Store::configure_connection`], so every query
    /// refused with "attempt to write a readonly database" and a readable map
    /// looked like no map at all. Recorded once at open so a write can be
    /// refused by name ([`Store::refuse_if_read_only`]) instead of by SQLite
    /// error code.
    read_only: bool,
    /// Why the full-text index was found damaged when this store was opened
    /// degraded (see [`ReaderMemory::tolerate_full_text_damage`]); `None` for
    /// every store that opened strictly.
    full_text_damage: Option<String>,
    /// Worktree root override when this `Store` is an immutable shared base
    /// snapshot (`?immutable=1`, `chmod 0444`) opened on behalf of a linked
    /// worktree by `StackedStore`. `None` for every ordinary or seeded store.
    repo_root_override: Option<String>,
    /// Number of [`Store::latest_extraction_for_path`] decodes performed on
    /// this handle.
    latest_extraction_for_path_calls: std::sync::atomic::AtomicU64,
    /// Number of deep [`Store::check_full_text_index_integrity`] scans run on
    /// this handle (incremented only when the FTS5 watermark is absent or stale).
    fts_deep_check_calls: std::sync::atomic::AtomicU64,
    /// Whether this handle knows the full-text index to be whole.
    fts_vouch: Mutex<integrity::FtsVouch>,
    /// Number of uncached [`Store::store_health`] probes performed on this
    /// handle (cache misses that inspected SQLite tables).
    store_health_probe_calls: std::sync::atomic::AtomicU64,
    /// Diagnostics from the most recent `save_generation_*` call recording
    /// which incremental persistence fast paths were taken.
    last_persist_stats: Mutex<Option<PersistFastPathStats>>,
    /// One-shot hint set by incremental builders (e.g. `devmap build`) when
    /// the resolution reuse cache guarantees that unaffected files' edges and
    /// unresolved calls are unchanged from the prior generation. Consumed and
    /// reset by the next `save_generation_*` call.
    trust_affected_resolution_scope: std::sync::atomic::AtomicBool,
    /// One-shot hint set by incremental builders when `resolution` passed to
    /// `save_generation_*` contains only the affected-file slice (plus all
    /// `WiredTo` edges) rather than the full corpus. Consumed and reset by
    /// the next `save_generation_*` call.
    scoped_resolution_slice: std::sync::atomic::AtomicBool,
    /// Number of `delta_file_state` rows decoded by
    /// `load_delta_resolution_edges*` on this handle.
    delta_file_state_rows_decoded: std::sync::atomic::AtomicU64,
    /// Number of `file_payloads.extraction_json` rows decoded by
    /// `latest_extractions_until` on this handle.
    latest_extractions_rows_decoded: std::sync::atomic::AtomicU64,
    /// The latest generation's full edge set, kept for the life of that
    /// generation.
    ///
    /// `latest_edges` re-ran a two-JOIN, fully-ordered scan of every edge on
    /// **every** request. Measured on this repository (71,598 edges, warm
    /// daemon): `impact` and `trace` cost 99.6-160 ms *regardless of `--depth`*
    /// — depth 1, 3 and 8 all landed within noise of each other — because the
    /// cost is the load, not the traversal.
    ///
    /// Caching it also *reduces* memory rather than adding to it, which is the
    /// opposite of what it looks like. The uncached daemon allocated a fresh
    /// 71,598-edge vector per query and did not give the memory back: RSS went
    /// 531.6 MB after startup -> 625.2 MB after 6 queries -> 801.4 MB after 26,
    /// about 10 MB per query of allocator churn. One retained copy replaces an
    /// The latest generation's edges and the adjacency over them, keyed by
    /// generation id.
    ///
    /// The one memo of a generation's edges. It used to sit beside a second
    /// one holding the `Vec<StoredEdge>` it was built from, so the rows were
    /// retained for the life of the process on top of the index — ~100 MB of
    /// `String`s that only `latest_edges` ever read again. The index now holds
    /// the generation's *interned* text and addresses it by rank, so the rows
    /// are built on demand and only for the edges an answer contains, and one
    /// memo is enough.
    ///
    /// Keyed by generation id, so a build that commits a new generation
    /// invalidates it by construction — there is no separate invalidation path
    /// to forget to call. Only the newest generation is held, so the memory is
    /// bounded by one edge set and not by the number of generations retained.
    /// The index is unfiltered; `min_confidence` is applied per request against
    /// the same rounding rule the SQL used, so the answer is unchanged.
    edge_index: Mutex<Option<(u32, std::sync::Arc<GenerationEdges>)>>,
    /// The latest loaded per-generation symbol, file-metadata, and bounded
    /// unattributed-site summary snapshot, keyed by generation id.
    summary_snapshot: Mutex<
        Option<(
            u32,
            std::sync::Arc<crate::summary_snapshot::GenerationSummarySnapshot>,
        )>,
    >,
    /// The latest loaded per-generation scoped attribution bucket index, keyed
    /// by generation id.
    scoped_attribution_cache: Mutex<
        Option<(
            u32,
            std::sync::Arc<crate::scoped_attribution::ScopedAttributionIndex>,
        )>,
    >,
    /// The latest generation's trimmed non-empty docstrings keyed by symbol
    /// qualified name, cached per generation id.
    ///
    /// Keyed by generation id and evicted on commit, so warm `ask` /
    /// `ask_evidence` calls skip `file_payloads` decompression and JSON
    /// decoding completely while bounding memory to one generation's
    /// docstrings.
    docstrings_cache: Mutex<Option<CachedDocstrings>>,
    /// `(generation, node_count, edge_count)` for the generation last asked
    /// about.
    ///
    /// `status` is the cheapest question the kernel answers and it scaled with
    /// the corpus — two `COUNT(*)`s over the generation's whole node and edge
    /// tables, per call, for numbers that cannot change while the generation
    /// stands. Rows are only inserted under a *new* generation id and only
    /// deleted a whole generation at a time, so the id is a complete key: a
    /// memo under it cannot go stale, it can only be replaced by a newer
    /// generation's. Only the newest asked-about generation is held, so this is
    /// three words of memory rather than a map that grows with history.
    generation_counts: Mutex<Option<(u32, usize, usize)>>,
    /// Symbols reachable through the full-text index, for a handle that cannot
    /// stamp the store: read-only, or in memory.
    ///
    /// The count is a join over every symbol of the generation, 6.5 ms warm and
    /// 74 ms cold on this repository's 15,034, against a `status` that otherwise
    /// costs ~3 ms. A handle that can stamp does not consult this: it counts, and
    /// the watermark it then leaves on disk answers for the unchanged store. So a
    /// held count can never be what a watermark is written from.
    ///
    /// Unlike `generation_counts` this is not immutable: index damage can arrive
    /// under a standing generation, from another process. It is therefore keyed
    /// the way `generation_checks` is, by generation *and* [`ConnectionStamp`],
    /// and bounded in age by [`GENERATION_CHECK_MAX_AGE`].
    fts_reachable: Mutex<Option<Keyed<usize>>>,
    /// The analysis status of the generation last asked about.
    ///
    /// Reading it means going to the summary blob, which on the ScholarLM corpus
    /// is milliseconds, and `devmap status` asks for it on every call. A health
    /// verdict, so a commit by another connection ends it, as it ends the rest of
    /// them (see `generation_checks`): `store_health` reads the row afresh after
    /// one, and the two must not disagree about one store.
    ///
    /// This handle's own writes do not end it, so the key is the `data_version`
    /// alone. A daemon asks on every drain, just after writing its queue, and no
    /// method of [`Store`] rewrites the status of a generation that stands: a save
    /// writes it under a new id, and a repair, which can replace the file, clears
    /// this.
    generation_analysis_status: Mutex<Option<Keyed<AnalysisStatus, i64>>>,
    /// Whole-generation reads `status` makes on every call.
    ///
    /// Scans of the generation's rows (`generation_files` for the payload
    /// identities and the file hashes, `generation_edges` for the confidence
    /// ladder, 14 to 18 ms on this repository). A reader with a small page
    /// cache paid for them again on every warm `status`; held, they are read
    /// once. Unlike `generation_counts` these are *not* keyed by the generation
    /// id alone: they are integrity checks, and a row they judge can be
    /// rewritten in place under a standing id by another connection (a kernel
    /// upgrade rewriting payload identities, a repair). Each is keyed by the
    /// generation and a [`ConnectionStamp`], so a commit by any other
    /// connection *or* by this store's own ends it, and bounded in age by
    /// [`GENERATION_CHECK_MAX_AGE`] so damage no key can see is still found.
    /// Only the newest key is held of each. The file-hash map is not capped:
    /// it is one `String` and one `u64` per indexed file (about 0.4 MB at
    /// 3,320 files) and lives as long as the `Store`.
    generation_checks: Mutex<GenerationChecks>,
    /// Cached read-only store health verdict for hot-path query and MCP
    /// surfaces, keyed by `(generation_id, pending_count, ConnectionStamp)`
    /// and bounded in age by [`GENERATION_CHECK_MAX_AGE`].
    store_health_cache: Mutex<Option<CachedStoreHealth>>,
    /// Last whole-tree source-freshness verdict from [`Store::status`].
    ///
    /// Query envelopes read this rather than re-walking the tree: status is the
    /// surface that verifies; queries disclose the last known verdict for the
    /// generation they answered from, or an explicit unverified reason when
    /// nothing has been checked in this process.
    source_freshness_cache: std::sync::Arc<Mutex<Option<CachedSourceFreshness>>>,
    /// Whether a live file watcher is reporting this store's edits. Set by the
    /// daemon for as long as its watcher runs ([`Store::set_watcher_live`]);
    /// false for the CLI and for an MCP-only process, which nothing watches.
    /// A verdict remembered while it was true is not aged out (see
    /// [`SOURCE_FRESHNESS_MAX_AGE`]).
    source_freshness_watcher_live: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Whether a query that finds its unwatched verdict aged out (or absent)
    /// may re-run the read-only source-freshness walk itself. Set by long-lived
    /// readers ([`Store::enable_lazy_source_verification`], the MCP server's
    /// store cache); a one-shot CLI process or hook never walks on a query.
    lazy_source_verification: std::sync::atomic::AtomicBool,
    /// Remembers when the last lazy walk started, so a store walks at most
    /// once per [`SOURCE_FRESHNESS_MAX_AGE`] however many queries ask. Held
    /// only to read and write that bookkeeping, never across the walk: a
    /// query that arrives during a walk reads the cached verdict (and is told
    /// a walk is running) instead of waiting for it.
    lazy_walk: Mutex<LazyWalk>,
}

/// A test's stand-in for the start of a lazy walk; see [`LazyWalk::probe`].
#[cfg(test)]
pub(crate) type WalkProbe = std::sync::Arc<dyn Fn(&std::sync::atomic::AtomicBool) + Send + Sync>;

/// State behind [`Store::query_source_freshness`]'s lazy re-walk.
#[derive(Default)]
pub(crate) struct LazyWalk {
    pub(crate) last_attempt: Option<std::time::Instant>,
    /// A walk is running now (set when it starts, cleared when it ends).
    pub(crate) in_flight: bool,
    /// Why the last walk could not decide (cancelled, failed, panicked, over
    /// the memory bound) and the generation it was walking, kept for the age
    /// window so a later query on that generation says so rather than reading
    /// as if no walk had been tried. Cleared when a walk starts.
    pub(crate) last_failure: Option<(u32, String)>,
    /// Walks started, for tests.
    #[cfg(test)]
    pub(crate) walks: usize,
    /// Runs in the walk's thread before the walk, with its cancel flag.
    #[cfg(test)]
    pub(crate) probe: Option<WalkProbe>,
    /// Overrides [`SOURCE_FRESHNESS_WALK_BUDGET`].
    pub(crate) budget: Option<std::time::Duration>,
    /// Overrides [`SOURCE_FRESHNESS_WALK_MAX_SOURCE_BYTES`].
    #[cfg(test)]
    pub(crate) max_source_bytes: Option<u64>,
    /// Stands in for the process-wide walk places.
    #[cfg(test)]
    pub(crate) slots: Option<std::sync::Arc<WalkSlots>>,
    /// Makes the walk thread fail to start, as the operating system can.
    #[cfg(test)]
    pub(crate) fail_spawn: bool,
}

/// A count of lazy walks running, with the most that may run at once.
pub(crate) struct WalkSlots {
    running: std::sync::atomic::AtomicUsize,
    limit: usize,
}

/// One running walk's place in a [`WalkSlots`]; freed on drop.
pub(crate) struct WalkSlot<'a>(&'a WalkSlots);

impl WalkSlots {
    pub(crate) const fn new(limit: usize) -> Self {
        Self {
            running: std::sync::atomic::AtomicUsize::new(0),
            limit,
        }
    }

    /// A place for one more walk, or `None` when `limit` are already running.
    pub(crate) fn acquire(&self) -> Option<WalkSlot<'_>> {
        use std::sync::atomic::Ordering;
        self.running
            .try_update(Ordering::AcqRel, Ordering::Acquire, |running| {
                (running < self.limit).then_some(running + 1)
            })
            .ok()
            .map(|_| WalkSlot(self))
    }
}

impl Drop for WalkSlot<'_> {
    fn drop(&mut self) {
        self.0
            .running
            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Every cached store in the process shares these places; see
/// [`MAX_CONCURRENT_LAZY_WALKS`].
#[cfg(not(test))]
pub(crate) static PROCESS_WALK_SLOTS: WalkSlots = WalkSlots::new(MAX_CONCURRENT_LAZY_WALKS);

/// Tests run in one process on many threads, so the process cap is replaced
/// per store ([`LazyWalk::slots`]); a store that sets none is uncapped.
#[cfg(test)]
pub(crate) static TEST_UNCAPPED_WALK_SLOTS: WalkSlots = WalkSlots::new(usize::MAX);

/// How long a held integrity answer may stand before it is read again.
///
/// Neither the generation, `data_version` nor the connection's own change
/// count moves for damage to pages (a bad sector, a file overwritten in place
/// by something that is not SQLite), so without a bound a pass read once would
/// be reported for the life of the process while a fresh read fails. Sixty
/// seconds: `status` is a health poll (session start, `mcp:doctor`, a human at
/// a prompt), not a per-query call, so the common poller pays the 14 to 18 ms
/// scan at most once a minute, while a fault that cannot be seen from the key
/// is reported within a minute. (How often hooks call `status` was not
/// measured; the bound is the largest delay in reporting damage judged
/// acceptable for a diagnostic, not a figure derived from the call rate.)
const GENERATION_CHECK_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(60);

/// How long a `fresh: true` verdict from [`Store::status`] may be repeated on
/// query envelopes before it is reported as unverified.
///
/// The bound applies only to a verdict **no watcher backs**: the CLI, and an
/// MCP-only process, where nothing reports an edit made after the walk. The
/// daemon marks the store watcher-live while its watcher runs, and a verdict
/// it remembers then is not aged out: an edit the watcher sees queues a path
/// and ends the verdict at once (a non-empty pending queue blocks the cached
/// answer), so a healthy watched daemon idle for an hour still answers
/// `fresh: true`. A watcher that stops, or a verdict remembered before it
/// started, falls back to this bound.
///
/// It is the same sixty seconds as [`GENERATION_CHECK_MAX_AGE`], the longest
/// the store already accepts for an unreported fault. What re-stamps a verdict
/// where no watcher backs it: `Store::status` (`devmap status`, the
/// `devmap_status` tool, the daemon's post-drain walk), the only caller of
/// the remember step, and in a long-lived reader (the MCP server's stores, see
/// [`Store::enable_lazy_source_verification`]) the query itself: a verdict
/// that is aged out, absent, or left describing an older generation by a build
/// in another process (a hook-triggered one) is re-walked on the next query, at
/// most once per bound per store, within [`SOURCE_FRESHNESS_WALK_BUDGET`]. A
/// walk that does not finish leaves the envelope unverified with the reason. A
/// one-shot process never walks on a query. A `fresh: false` verdict is not
/// aged into null: it stays false until a walk (`status`, or the lazy one past
/// the bound) says otherwise.
pub const SOURCE_FRESHNESS_MAX_AGE: std::time::Duration = std::time::Duration::from_secs(60);

/// How long a query waits for its own lazy source-freshness re-walk before it
/// cancels it and answers `fresh: null` with the age and the reason, as it did
/// before the walk existed.
///
/// This is when the cancel is sent. The walk runs on a scoped thread the query
/// joins, so the query's wait is this budget plus the time the walk takes to
/// notice the cancel. It notices between and inside its scan phases, and while
/// it waits for the connection (see [`WalkCancelScope`]), which is where a
/// walk blocked behind a writer would otherwise carry the query past the
/// budget.
/// What it does not interrupt, once it holds the connection, is each single
/// statement: the repository-root read, the stored-hash read, the
/// discovery-inventory read and the final generation-and-pending read, each of
/// which can also wait up to SQLite's `busy_timeout` (5 s, `Store::BUSY_TIMEOUT`)
/// for another process's lock. Nor does it interrupt the in-memory delta
/// comparison. The query's wait can exceed the budget by the longest of those.
///
/// One wait is unbounded by design: after a walk panic, the repair (a ROLLBACK
/// of any transaction the unwind left open, then clearing the mutex poison)
/// waits for the connection without a bound, because a store left poisoned
/// would refuse every later query.
/// Queries beside a running walk never join it.
pub const SOURCE_FRESHNESS_WALK_BUDGET: std::time::Duration =
    std::time::Duration::from_millis(1500);

/// Walk budget for one-shot CLI queries when lazy source verification is
/// enabled, so small repositories verify inline while large trees cancel within
/// the CLI latency bound.
pub const CLI_SOURCE_FRESHNESS_WALK_BUDGET: std::time::Duration =
    std::time::Duration::from_millis(30);

/// The most source text one lazy walk may hold in memory. The scan reads every
/// indexable source into memory (the comparison needs their hashes), outside
/// the reader's page-cache bound ([`ReaderMemory`]), so a walk over a larger
/// tree stops with a reason instead of growing the MCP process; `devmap status`
/// has no such bound. Overshoot is at most one read ceiling per rayon thread.
pub const SOURCE_FRESHNESS_WALK_MAX_SOURCE_BYTES: u64 = 256 * 1024 * 1024;

/// The most lazy walks running at once in this process, across every cached
/// store. A query that finds the cap reached answers its own fallback verdict
/// and does not start a walk or spend the store's walk window, so the next
/// query past the cap tries again. Bounds the CPU, descriptors and (with
/// [`SOURCE_FRESHNESS_WALK_MAX_SOURCE_BYTES`]) the memory a burst of stale
/// stores can spend at once.
pub const MAX_CONCURRENT_LAZY_WALKS: usize = 2;

#[cfg(test)]
thread_local! {
    /// Added to the memo clock by tests, so age is advanced and never slept.
    static MEMO_CLOCK_SKEW: std::cell::Cell<std::time::Duration> =
        const { std::cell::Cell::new(std::time::Duration::ZERO) };
}

/// The memo's clock: `Instant::now()`, plus the test skew under `cfg(test)`.
fn memo_now() -> std::time::Instant {
    #[cfg(test)]
    {
        std::time::Instant::now() + MEMO_CLOCK_SKEW.with(std::cell::Cell::get)
    }
    #[cfg(not(test))]
    {
        std::time::Instant::now()
    }
}

/// What one connection's view of the database looked like when a held answer
/// was read.
///
/// `data_version` is SQLite's `PRAGMA data_version`: it changes when a
/// *different* connection commits. `changes` is this connection's own
/// `total_changes()`: it counts every row the connection's `INSERT`, `UPDATE`
/// and `DELETE` statements (triggers included) have touched, so it moves on
/// every write this store makes without any write path having to remember to
/// say so. The pair covers every committed row change from any connection; what
/// it cannot see (page damage, DDL, an in-place overwrite of the file) is what
/// [`GENERATION_CHECK_MAX_AGE`] bounds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ConnectionStamp {
    data_version: i64,
    changes: u64,
}

/// A value computed for one generation as one connection saw it, and when.
///
/// `S` is what ends it besides the generation and its age: any commit
/// ([`ConnectionStamp`]), or only another connection's (its `data_version`).
#[derive(Debug)]
struct Keyed<T, S = ConnectionStamp> {
    generation: u32,
    stamp: S,
    held_at: std::time::Instant,
    value: T,
}

impl<T, S: PartialEq> Keyed<T, S> {
    fn new(generation: u32, stamp: S, value: T) -> Self {
        Self {
            generation,
            stamp,
            held_at: memo_now(),
            value,
        }
    }

    /// The held value, if it was read for this generation and stamp and is
    /// younger than [`GENERATION_CHECK_MAX_AGE`].
    fn holds(slot: &Option<Self>, generation: u32, stamp: S) -> Option<&T> {
        let now = memo_now();
        slot.as_ref()
            .filter(|held| {
                held.generation == generation
                    && held.stamp == stamp
                    && now.saturating_duration_since(held.held_at) < GENERATION_CHECK_MAX_AGE
            })
            .map(|held| &held.value)
    }
}

/// Memo of the integrity answers `status` repeats; see
/// [`Store::generation_checks`].
#[derive(Debug, Default)]
struct GenerationChecks {
    /// Every file's payload identity is the running build's.
    payload_current: Option<Keyed<bool>>,
    /// Edges whose confidence contradicts their resolution.
    edge_confidence_mismatches: Option<Keyed<usize>>,
    /// Path to content hash, for the freshness comparison.
    file_hashes: Option<Keyed<std::sync::Arc<BTreeMap<String, u64>>>>,
    /// No unconverted payload was found (a clean answer only; a fault is
    /// re-read, since another process's writer open can heal it).
    payload_encoding_clean: Option<Keyed<()>>,
    /// Parsed `resolution_rate` from `generations.analysis_json`, populated
    /// during single-pass `status` analysis parsing.
    resolution_rate: Option<Keyed<Option<devmap_analyze::ResolutionRate>>>,
    /// The analysis document without its two unbounded arrays, as JSON text.
    /// See `Store::bounded_analysis_in`.
    bounded_analysis: Option<Keyed<std::sync::Arc<str>>>,
}

/// Process-local memo of the last [`Store::status`] source check.
#[derive(Debug, Clone)]
struct CachedSourceFreshness {
    /// When `status` finished the walk, on the memo clock.
    verified_at: std::time::Instant,
    /// A live watcher was reporting this store's edits when the walk finished.
    watcher_backed: bool,
    generation_id: u32,
    fresh: Option<bool>,
    reason: Option<String>,
}

/// Read-only store health verdict for hot-path query and MCP surfaces.
///
/// Inspects generation presence, full-text search index readability (without a
/// whole-symbol-count scan), extraction payload currency, resolver stamp state,
/// quarantined pending paths, and the latest generation's analysis status —
/// without walking the working tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreHealthSummary {
    /// Latest persisted generation id, or `None` when the store is unbuilt.
    pub generation_id: Option<u32>,
    /// Number of queued paths in `pending_paths`.
    pub pending_count: usize,
    /// Number of quarantined paths (`attempts >= MAX_PENDING_ATTEMPTS`).
    pub quarantined_count: usize,
    /// Why the full-text search index is unreadable (hot-path check), if any.
    pub search_index_damage: Option<String>,
    /// Whether the latest generation's extraction payloads are obsolete.
    pub extraction_obsolete: bool,
    /// Combined degraded reason across search damage, obsolete extraction,
    /// resolver stamp mismatch, quarantined paths, partial/timeout analysis, or
    /// unreadable health checks; `None` when healthy.
    pub degraded_reason: Option<String>,
}

impl StoreHealthSummary {
    /// Whether any degraded condition is active on this store.
    pub fn is_degraded(&self) -> bool {
        self.search_index_damage.is_some()
            || self.extraction_obsolete
            || self.degraded_reason.is_some()
    }

    /// Whether the store requires a rebuild (`search_index_damage` or obsolete
    /// extraction payloads).
    pub fn rebuild_required(&self) -> bool {
        self.search_index_damage.is_some() || self.extraction_obsolete
    }
}

/// Cached [`StoreHealthSummary`] keyed by generation id, pending queue count,
/// and [`ConnectionStamp`], bounded in age by [`GENERATION_CHECK_MAX_AGE`].
#[derive(Debug, Clone)]
struct CachedStoreHealth {
    generation_id: u32,
    pending_count: usize,
    stamp: ConnectionStamp,
    held_at: std::time::Instant,
    summary: StoreHealthSummary,
}

/// A held cross-process writer lock on one store (K13).
///
/// Released when dropped — and, because it is an `flock`, also when the holding
/// process dies. That is the whole reason for using one rather than a marker
/// file: a build killed with SIGKILL leaves nothing behind to clean up, whereas
/// a stale marker would wedge every later build until someone deleted it by
/// hand.
///
/// An in-memory store holds `file: None`. That is not a check being skipped: an
/// in-memory database is private to one process and one `Store`, whose own
/// mutex already serialises writers, so there is no second writer for a
/// cross-process lock to exclude.
#[derive(Debug)]
pub struct WriterLock {
    file: Option<devmap_extract::safe_fs::SafeFile>,
    path: Option<std::path::PathBuf>,
}

/// What a writer-lock wait looks like to the caller watching it: the lock file,
/// how long the wait has run and the bound it will end at.
#[derive(Debug, Clone, Copy)]
pub struct WriterLockWait<'a> {
    pub lock_path: &'a Path,
    pub waited: std::time::Duration,
    pub bound: std::time::Duration,
}

/// The refusal a bounded writer-lock wait ends with when another holder kept
/// the lock for the whole bound. A type of its own so a caller that treats
/// contention as "try later" (a best-effort sweep) can tell it apart from a
/// lock that could not be taken at all, which says nothing about ownership.
/// Its message is the one this refusal has always carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriterLockHeld {
    pub lock_path: std::path::PathBuf,
    /// The pid the holder recorded, or `"unknown"`.
    pub holder_pid: String,
    pub waited: std::time::Duration,
}

impl std::fmt::Display for WriterLockHeld {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "another devmap writer holds {:?} (pid {}); waited {:?}. Wait for it to finish, or stop that process.",
            self.lock_path, self.holder_pid, self.waited
        )
    }
}

impl std::error::Error for WriterLockHeld {}

impl WriterLockWait<'_> {
    /// The pid the holder recorded, or `"unknown"`. Reads the lock file, so a
    /// watcher that reports on every poll should ask only when it reports.
    pub fn holder_pid(&self) -> String {
        Store::writer_lock_holder(self.lock_path)
    }
}

impl WriterLock {
    /// The lock file backing this guard, or `None` for an in-memory store.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Whether a real cross-process lock is held, as opposed to the in-memory
    /// no-op. Callers that need to *assert* exclusivity ask this rather than
    /// inferring it from the guard's existence.
    pub fn is_held(&self) -> bool {
        self.file.is_some()
    }
}

impl Drop for WriterLock {
    fn drop(&mut self) {
        if let Some(file) = self.file.take() {
            if let (Some(path), Some(held)) = (self.path.as_ref(), held_writer_locks().as_mut()) {
                held.remove(path);
            }
            // Explicit rather than relying on close-releases-flock, so the
            // release is a statement in the code and not a side effect of drop
            // order. A failure here is not actionable — the descriptor closes
            // on the next line either way, which releases the lock.
            let _ = file.unlock();
        }
    }
}

/// What a query envelope discloses about whole-tree source freshness.
///
/// Owned here so the store can answer without depending on the query crate;
/// [`devmap_query::SourceFreshness`] is the wire twin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuerySourceFreshness {
    pub fresh: Option<bool>,
    pub generation_id: Option<u32>,
    pub reason: Option<String>,
    /// Milliseconds since `status` last walked the tree for this verdict.
    /// `None` when no walk backs the answer.
    pub verified_age_ms: Option<u64>,
}

impl QuerySourceFreshness {
    pub fn unverified(reason: impl Into<String>) -> Self {
        Self {
            fresh: None,
            generation_id: None,
            reason: Some(reason.into()),
            verified_age_ms: None,
        }
    }
}

/// Capped inventory of how the working tree differs from the indexed generation.
///
/// Present on status when source freshness is false because the tree differs.
/// Counts are complete; `sample_paths` is a capped listing so an operator can
/// act without opening the database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceTreeDelta {
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
    /// Paths skipped for exceeding the source size limit that the generation
    /// does not record that way: an indexed file that grew past the limit, or
    /// an over-limit file the generation never listed. Never counted in
    /// `removed` — see `FileDelta::over_limit`.
    pub over_limit: usize,
    pub sample_paths: Vec<String>,
}

impl SourceTreeDelta {
    /// How many paths [`Store::status`] names in `sample_paths`.
    pub const SAMPLE: usize = 20;
}

#[derive(Debug, Clone)]
pub struct StoreStatus {
    pub db_path: String,
    pub latest_generation: Option<u32>,
    pub pending_count: usize,
    pub node_count: usize,
    pub edge_count: usize,
    pub degraded_reason: Option<String>,
    /// Current source bytes match the stored inventory. None means not verified.
    pub source_freshness: Option<bool>,
    /// When `source_freshness` is false because the tree differs: counts plus a
    /// capped path sample. Absent for other degradations and when fresh.
    pub source_delta: Option<SourceTreeDelta>,
    /// Stored parser/analyzer identity matches this binary. A parser-free reader
    /// leaves this unknown; source verification remains independent.
    pub analyzer_freshness: Option<bool>,
    pub quarantined_count: usize,
    /// Up to [`Store::DEGRADED_SAMPLE`] of the quarantined paths, oldest first.
    ///
    /// K1(g): the degraded reason used to be a bare count — "64 path(s)
    /// exceeded the retry threshold" — which tells an operator that something
    /// is stuck and nothing about what. On the store this was measured against,
    /// the 64 were paths under a *previous* location of the repository, a 30 MB
    /// vendored `parser.c` that can never fit under `MAX_SOURCE_BYTES`, and
    /// directories: every one of them diagnosable on sight, and none of them
    /// visible.
    ///
    /// A sample, and labelled as one. `quarantined_count` carries the true
    /// total, because a capped list that reads as the whole set is the failure
    /// this codebase treats as worse than a visible gap.
    pub quarantined_paths: Vec<String>,
    /// What the latest generation could not read, by path.
    ///
    /// `degraded_reason` has always carried the three *numbers* — "2 file(s)
    /// failed to parse, 1 recovered by pattern, 1 refused by discovery" — and
    /// nothing anywhere carried the paths, so an operator could not tell a
    /// correct refusal (a 30.6 MB vendored `parser.c` against a 1 MiB ceiling)
    /// from a broken one without opening the database by hand. Each list is
    /// capped at [`crate::COVERAGE_GAP_SAMPLE`] and carries its own total.
    pub coverage_gaps: CoverageGaps,
    /// The latest generation's `head_sha`, read in the snapshot that fixes the
    /// generation, counts, gaps and provenance (not the source-freshness walk,
    /// which runs after it). A surface that re-read it later could pair
    /// generation N with generation N+1's head. `None` with no generation, or
    /// when it could not be read (see [`Self::provenance_error`]).
    pub head_sha: Option<String>,
    /// The repository root the latest generation answers to (honouring a
    /// caller's override), read in the same snapshot as [`Self::head_sha`].
    pub repo_root: Option<String>,
    /// Why `head_sha` or `repo_root` could not be read, when one could not
    /// (already joined into `degraded_reason`). `None` is a clean read.
    pub provenance_error: Option<String>,
    /// How the latest generation's resolver stamp relates to this binary,
    /// read once, in the same snapshot. `Err` carries the read failure so a
    /// stamp that could not be read is never taken for current.
    pub resolver_stamp: std::result::Result<ResolverStamp, String>,
    /// Policy exclusion rule-set stamp recorded on the latest generation.
    pub policy_rule_set: Option<String>,
    /// Whether the recorded policy rule-set stamp matches the current
    /// `DEVMAP_INDEX_EXCLUDES` policy. `None` when no generation or no stamp.
    pub policy_stamp_current: Option<bool>,
    /// Whether the full-text search index was found damaged during the status
    /// snapshot (`fts_health_locked` returned `Some(_)`). Reused by CLI and
    /// MCP status handlers so status runs at most one FTS5 health check per call.
    pub search_index_damaged: bool,
}

impl StoreStatus {
    /// Freshness is independent of whether the persisted graph can be queried.
    /// This verdict is only as recent as the source verification in Store::status.
    pub fn is_fresh(&self) -> bool {
        self.latest_generation.is_some()
            && self.pending_count == 0
            && self.degraded_reason.is_none()
            && self.source_freshness == Some(true)
            && self.analyzer_freshness == Some(true)
    }

    /// One contract for CLI, daemon and embedded readers. An absent generation
    /// or a pending queue must explain a false verdict even without store damage.
    pub fn freshness_reason(&self) -> Option<String> {
        if let Some(reason) = &self.degraded_reason {
            return Some(reason.clone());
        }
        if self.latest_generation.is_none() {
            return Some(
                "this store holds no generation: nothing has been indexed yet — run `devmap build`"
                    .to_string(),
            );
        }
        if self.pending_count > 0 {
            return Some(format!(
                "{} source change(s) are pending",
                self.pending_count
            ));
        }
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalCheckpointMode {
    Truncate,
    Passive,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WalCheckpointResult {
    pub mode: WalCheckpointMode,
    pub busy: i64,
    pub log_frames: i64,
    pub checkpointed_frames: i64,
}

/// A caller listing and the unfiltered total it is measured against, from one
/// generation.
///
/// `preview` reports how many callers the confidence floor excluded, as
/// `count_callers_of(.., 0.0) - callers.len()`. Taken from two separate reads
/// those numbers can describe two generations, and the subtraction is
/// saturating — so when the newer generation has fewer callers the difference
/// clamps to zero and `preview` reports that the floor hid nothing. "No
/// ambiguous callers" and "I counted a different corpus" then look identical,
/// which is the reading that lets an edit through as safe.
#[derive(Debug, Clone)]
pub struct CallersPage {
    pub generation: u32,
    /// Callers at or above the requested floor.
    pub callers: Vec<StoredEdge>,
    /// Callers at floor 0.0 — the denominator the floor is measured against.
    pub total_unfiltered: usize,
}

/// The dead-symbol rows and the analysis that qualifies them, from one
/// generation.
///
/// `dead_symbols` attaches a coverage disclosure derived from
/// `AnalysisSummary` to rows read separately. Two reads, two generations: the
/// disclosure could say the corpus was fully covered while the rows came from a
/// generation that was not, which is the exact combination that promotes a
/// finding from "look at this" to "safe to delete".
#[derive(Debug, Clone)]
pub struct DeadPage {
    pub generation: u32,
    pub analysis: Option<AnalysisDisclosure>,
    /// Abandoned cycles found in the same generation, or `None` when the
    /// generation predates the pass or its analysis could not be read.
    ///
    /// Carried on the page rather than fetched separately for the reason the
    /// disclosure is: a cluster list from one generation beside single-symbol
    /// rows from another is the "safe to delete" upgrade
    /// [`Self::analysis`] exists to prevent, one level out.
    ///
    /// Bounded at the source — `DEAD_CLUSTER_CAP` clusters of
    /// `DEAD_CLUSTER_MEMBER_CAP` members — so this is at most a few tens of
    /// kilobytes and needs no budget of its own. It is read with its own
    /// `json_extract` rather than folded into `AnalysisDisclosure`, which is
    /// parsed on many query paths that have no use for it.
    pub dead_clusters: Option<DeadClusterScan>,
    /// Unwired source files and exclusion coverage counts for the same
    /// generation, or `None` when the generation predates the pass or its
    /// analysis could not be read.
    pub unwired: Option<devmap_analyze::UnwiredScan>,
    /// Non-exempt rows, ranked, at most the requested limit.
    pub rows: Vec<DeadSymbolReport>,
    /// Every non-exempt row in this generation, independent of the limit.
    ///
    /// The denominator, and the reason the limit is safe. `Response` carries
    /// `shown + hidden == total` and clients enforce it, so a bounded read that
    /// also shrank the count would not merely under-report — it would turn
    /// "66 of 80,000" into "66 of 66", which is the flattering reading of a
    /// list that was cut off.
    pub total_non_exempt: usize,
    /// Every exempt row of the same generation, counted per language and
    /// reason token: the population the list above never examined.
    ///
    /// Read in the same snapshot as the rows, for the reason `analysis` is: a
    /// disclosure from one generation beside findings from another describes
    /// neither.
    pub excluded: devmap_analyze::model::ExcludedPopulation,
}

/// Optional filters applied inside SQL when querying dead symbols, and to
/// `unreachable_files` / `unwired_candidates` (via `paths` and `languages`).
#[derive(Debug, Clone, Default)]
pub struct DeadFilter {
    pub paths: Vec<String>,
    pub languages: Vec<String>,
    pub kinds: Vec<String>,
    pub min_confidence: f32,
}

impl DeadFilter {
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
            && self.languages.is_empty()
            && self.kinds.is_empty()
            && self.min_confidence <= 0.0
    }
}

/// One consistent snapshot of a search: the matching rows, the count they were
/// drawn from, the repo root they resolve against, and the disclosure that says
/// how much of the repository the corpus behind them covers — all from the same
/// generation. See [`Store::search_page`] for why they must travel together.
#[derive(Debug, Clone)]
pub struct SearchPage {
    pub generation: u32,
    pub total: u32,
    pub rows: Vec<StoredSymbol>,
    pub repo_root: Option<String>,
    /// How much of the repository this generation actually read.
    ///
    /// Travels with the rows for the reason [`DeadPage`] states: a disclosure
    /// resolved by a second "latest" read could describe a generation the
    /// answer did not come from, and a coverage claim about the wrong corpus is
    /// worse than none. `None` means the analysis blob could not be read, which
    /// is itself a check that did not run — not a clean corpus.
    pub analysis: Option<AnalysisDisclosure>,
    /// Set when the page was cut by a path, language or kind filter. The
    /// counts here are the filtered corpus, not the name-match total — that
    /// stays in [`Self::total`].
    pub narrowing: Option<SearchNarrowing>,
}

/// Path, language and kind bounds applied to one keyword page, plus the
/// corpus sizes the answer echoes. Kinds are canonical `SymbolKind::as_str`
/// spellings. Paths are repository-relative and already checked.
#[derive(Debug, Clone)]
pub struct SearchNarrowing {
    pub paths: Vec<String>,
    pub languages: Vec<String>,
    pub kinds: Vec<String>,
    /// Files matching the path and language, or files holding the kind when
    /// only a kind was given.
    pub files: u32,
    /// Symbols matching path, language and kind.
    pub symbols: u32,
    /// Files in the generation, measured in SQL. A caller that has an analysis
    /// disclosure prefers that count when it is non-zero.
    pub corpus_files: u32,
    /// Symbols in the generation, measured in SQL.
    pub corpus_symbols: u32,
}

/// Caller-supplied keyword narrowing. Empty lists admit everything on that axis.
#[derive(Debug, Clone, Default)]
pub struct KeywordNarrowing {
    pub paths: Vec<String>,
    pub languages: Vec<String>,
    pub kinds: Vec<String>,
}

impl KeywordNarrowing {
    pub fn active(&self) -> bool {
        !self.paths.is_empty() || !self.languages.is_empty() || !self.kinds.is_empty()
    }
}

/// One literal site persisted for a generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredLiteral {
    pub file_path: String,
    pub line: u32,
    pub span_start: u32,
    pub value: String,
    pub qualified_name: String,
    pub symbol_name: String,
}

/// A counted page of literal sites from one generation. `rows` may be shorter
/// than `total` when the page cap cut the read; the caller still reports `total`.
#[derive(Debug, Clone)]
pub struct LiteralPage {
    pub total: u32,
    pub rows: Vec<StoredLiteral>,
}

/// Every file one generation indexed, as `(path, language)`; see
/// [`Store::all_symbols_page_with_files`].
pub type IndexedFiles = Vec<(String, String)>;

/// File parse state, touching edges, and coverage from one pinned generation.
#[derive(Debug, Clone)]
pub struct FileEdges {
    pub generation: u32,
    pub file: StoredFile,
    /// Edges written in this file (`source_file == file`): its dependencies.
    pub edges: Vec<StoredEdge>,
    /// Edges from other files into this one, at the same confidence floor.
    /// Not in `edges`; counted so an answer can say they were left out.
    pub inbound_edges: usize,
    pub analysis: Option<AnalysisDisclosure>,
}

/// Which endpoint of an edge must be the file a per-file read names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EdgeSide {
    /// `source` is the file: what the file depends on.
    Outbound,
    /// Either endpoint is the file.
    Either,
}

/// Symbols declared in one file in the latest generation, with that
/// generation's identity so a caller can compare `head_sha` to the one they
/// asked for.
///
/// Travels as one page for the same reason [`SearchPage`] does: the rows and
/// the generation they came from must be one snapshot. A second "latest"
/// read for the head SHA could describe a different generation.
#[derive(Debug, Clone)]
pub struct FileSymbolsPage {
    pub generation: u32,
    pub head_sha: String,
    pub rows: Vec<StoredSymbol>,
}

/// Symbols declared across a batch of files in the latest generation, with
/// that generation's identity so a caller can compare `head_sha` to the one
/// they asked for.
///
/// Travels as one page for the same reason [`FileSymbolsPage`] does: every
/// chunked query runs inside one `DEFERRED` snapshot, so every file's rows and
/// the generation `head_sha` come from the same snapshot.
#[derive(Debug, Clone)]
pub struct MultiFileSymbolsPage {
    pub generation: u32,
    pub head_sha: String,
    pub rows_by_path: BTreeMap<String, Vec<StoredSymbol>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredSymbol {
    pub name: String,
    pub qualified_name: String,
    pub kind: String,
    pub path: String,
    pub span_start: usize,
    pub span_end: usize,
    pub is_exported: bool,
    /// Source identity from the same generation as the symbol row.
    pub content_hash: u64,
}

/// Lightweight symbol definition row read directly from `payload_nodes`
/// (prefiltered via `nodes_fts`), without decoding `file_payloads.extraction_json`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredSymbolDefinition {
    pub file_path: String,
    pub language: String,
    pub name: String,
    pub qualified_name: String,
    pub kind: String,
    pub is_exported: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredEdge {
    pub source_file: String,
    pub target_file: String,
    pub source_symbol: String,
    pub target_symbol: String,
    pub edge_kind: String,
    pub confidence: f32,
    /// `generation_edges.resolution` as stored: the resolver's evidence kind
    /// (`StoredResolutionKind::label`), or `None` on a row written before the
    /// column existed. Decoded by `edge_resolution`, which labels the `None`
    /// case as a reconstruction rather than a reading.
    pub resolution: Option<String>,
}

/// One generation's `paths` rows, ordered once so a path comparison is a `u32`
/// comparison.
///
/// The edge read orders ~100k rows on two path strings. Interning them here
/// costs one scan of a 1,567-row table and turns both keys into ranks whose
/// integer order *is* the byte order of the paths they stand for — see
/// [`edge_read_order`].
struct PathRanks {
    /// Paths in ascending byte order. A rank indexes this.
    ordered: Vec<String>,
    /// `paths.id` to its rank in [`Self::ordered`].
    rank_by_id: std::collections::HashMap<i64, u32>,
}

impl PathRanks {
    fn read(conn: &Connection) -> Result<Self> {
        let mut stmt = conn.prepare("SELECT id, path FROM paths")?;
        let mut rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>>>()?;
        // Byte order, which is what SQLite's default BINARY collation compares
        // and therefore what the `ORDER BY sp.path, tp.path` this replaces was.
        rows.sort_unstable_by(|left, right| left.1.cmp(&right.1));
        let rank_by_id = rows
            .iter()
            .enumerate()
            .map(|(rank, (id, _))| (*id, rank as u32))
            .collect();
        Ok(Self {
            ordered: rows.into_iter().map(|(_, path)| path).collect(),
            rank_by_id,
        })
    }

    /// The rank of a `paths.id`, or an error.
    ///
    /// An edge naming a path row that is not there is a **refusal**, not a
    /// dropped edge. The `INNER JOIN` this replaces answered the same question
    /// by omitting the row, so a store whose `paths` table had lost an entry
    /// answered "nothing depends on this" from a graph it had only partly
    /// read — the same failure `edge_kind_from_stored` refuses for an unknown
    /// kind. `generation_edges.source_file_id` is `REFERENCES paths(id)`, so a
    /// well-formed store cannot reach this.
    fn rank_of(&self, id: i64) -> Result<u32> {
        self.rank_by_id.get(&id).copied().ok_or_else(|| {
            refusal(format!(
                "generation edge names path id {id}, which is not in `paths`; \
                 the store is inconsistent and answering over the edges that \
                 remain would be a wrong answer rather than a partial one"
            ))
        })
    }

    fn path_of(&self, rank: u32) -> &str {
        &self.ordered[rank as usize]
    }

    /// How many distinct `paths` rows this generation's store holds.
    fn len(&self) -> usize {
        self.ordered.len()
    }
}

/// Everything about an edge that a generation stores, as one hashable value.
///
/// The identity a v18 validity range is keyed on: two rows with this tuple are
/// the same edge, and a build that re-derives it leaves the existing row alone.
/// Every column of `edge_rows` except the range itself and the row id is here,
/// deliberately — a column left out would let a build silently keep a row whose
/// stored value it no longer agrees with, which is the carry-forward staleness
/// the edge loop's comment describes and refuses.
///
/// `Cow` because the two sides come from different places: the resolved side
/// borrows out of `ResolutionResult` (no allocation for ~100k edges) and the
/// stored side owns what SQLite handed back. `Cow`'s `Eq` and `Hash` are the
/// underlying `str`'s, so borrowed and owned compare as the strings they are.
///
/// The confidence is the `f64` SQLite stores, compared by bit pattern: `f64` is
/// not `Eq`, and any rounding here would merge two rows the read path can tell
/// apart.
#[cfg(feature = "parse")]
#[derive(PartialEq, Eq, Hash)]
struct EdgeTuple<'a> {
    source_file_id: u32,
    target_file_id: u32,
    source_symbol: std::borrow::Cow<'a, str>,
    target_symbol: std::borrow::Cow<'a, str>,
    edge_kind: std::borrow::Cow<'a, str>,
    confidence: u64,
    resolution: Option<std::borrow::Cow<'a, str>>,
    candidate_total: Option<i64>,
}

/// The end of a bucket chain. `u32::MAX` rather than `Option<u32>` so the array
/// is four bytes an entry: it has one slot per resolved edge, and this store
/// writes 102,083 of them.
#[cfg(feature = "parse")]
const NO_MORE_IN_BUCKET: u32 = u32::MAX;

/// The digest a payload is keyed on beside the file, the content and the
/// extractor's version strings: 128 bits over the three documents a
/// `file_payloads` row holds, as written.
///
/// The version strings name an extractor; they do not name what it produced.
/// Two binaries that report one version -- a lane build under an open
/// `EXTRACTION_SCHEMA_VERSION`, a build interrupted by a wall-clock budget --
/// give different documents for one file, and the rows derived from a payload
/// (symbols, literals, full-text entries) are a function of the document. Keying
/// reuse on the documents makes "the stored payload is this extraction" true by
/// identity rather than by a spot check, and gives a different output its own
/// payload, so a retained generation keeps reading the rows it was built with.
///
/// Two hashers over the same bytes, the second behind a salt, as
/// [`RowSetDigest`] does: a false "same payload" needs both 64-bit halves to
/// collide. `DefaultHasher::new` is fixed-key SipHash, stable for a pinned
/// toolchain; a toolchain whose hash differs makes every stored digest read as a
/// different payload, which costs one rewritten payload per file and is
/// reclaimed by retention, never a wrong answer. The strings are hashed with
/// their lengths (`str::hash` terminates each), so moving a byte from one
/// document to the next changes the digest.
///
/// Not gated on `parse`: the migration to v28 computes it for the payloads a
/// v27 store already holds, in builds that link no grammar.
pub(crate) fn payload_digest(
    parse_outcome_json: &str,
    engine_json: &str,
    extraction_json: &str,
) -> [u8; 16] {
    use std::hash::{Hash, Hasher};
    const SALT: u64 = 0xD6E8_FEB8_6659_FD93;
    let mut lo = std::collections::hash_map::DefaultHasher::new();
    let mut hi = std::collections::hash_map::DefaultHasher::new();
    SALT.hash(&mut hi);
    for document in [parse_outcome_json, engine_json, extraction_json] {
        document.hash(&mut lo);
        document.hash(&mut hi);
    }
    let mut digest = [0u8; 16];
    digest[..8].copy_from_slice(&lo.finish().to_le_bytes());
    digest[8..].copy_from_slice(&hi.finish().to_le_bytes());
    digest
}

/// A 64-bit digest of a row's identity, for bucketing only.
///
/// **Never an answer.** Every candidate a bucket offers is compared field by
/// field against the row before it is treated as the same row, so two identities
/// that digest alike are still two identities. The digest exists because the
/// alternative — a `HashMap` keyed by the identity itself — stores the identity
/// twice, once in `resolution` and once in the map, and that second copy is
/// 160 bytes an edge. Measured by `verify.sh` gate 6, which bounds the kernel's
/// memory per unit of ambiguity fan-out: the map put the probe at 116-118 % of
/// its model against a 115 % cap, over five interleaved runs where the base
/// binary measured 100-103 %.
///
/// `DefaultHasher::new` seeds from fixed keys, not from `RandomState`, so one
/// binary buckets the same way on every run — the standard library guarantees
/// only that every `DefaultHasher` built by `new` agrees with every other, and
/// not that the digest survives a Rust upgrade. Nothing here needs more than
/// that: the digest is never stored, never compared across processes, and never
/// leaves this call. A build whose internal structure is the same run to run is
/// simply easier to reason about than one whose is not.
#[cfg(feature = "parse")]
fn identity_digest<T: std::hash::Hash>(identity: &T) -> u64 {
    use std::hash::Hasher;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    identity.hash(&mut hasher);
    hasher.finish()
}

/// A 128-bit digest of a *multiset* of row identities, and its size.
///
/// One source file's contribution to a ranged relation, as one comparable
/// value. Two files' row sets are the same set exactly when their digests
/// agree — practically, not provably, and the size of that gap is the whole
/// safety argument, so it is stated rather than assumed:
///
/// * **Order-independent, multiplicity-aware.** The combiner is wrapping
///   addition, which makes the digest a function of the multiset alone. That
///   matters twice. The resolver's emission order within a file is not a
///   promise anyone has made, so an order-sensitive digest would report false
///   differences and quietly give back the saving. And `XOR` — the other
///   obvious combiner — would make a row cancel its own duplicate, so a file
///   holding a tuple twice and one holding it four times would digest alike.
///   475 edge tuples and 12,424 ledger tuples of this repository occur more
///   than once in a single generation, so that is a live case and not a
///   theoretical one.
/// * **128 bits, from two independent hashes.** `lo` and `hi` are
///   [`identity_digest`] of the identity and of the identity behind a
///   domain-separating salt — the same PRF on two different messages. A false
///   "unchanged" needs the changed multiset to preserve `rows`, `lo` and `hi`
///   at once; for row digests that behave as random 64-bit values that is
///   ~2^-128 per file per build, against ~1,600 files and one build per edit.
/// * **The count is carried, not derived.** It is a third field rather than a
///   convenience: `rows` alone catches every change that adds or removes rows,
///   which is most of them, without either sum being consulted.
///
/// The identity hashed is [`EdgeTuple`] / [`UnresolvedTuple`] itself, never a
/// hand-picked subset of their columns. That is the point of load in this whole
/// design: a column added to an identity is a column the digest covers on the
/// same commit, and there is no second list of "the fields that matter" to fall
/// out of step with the first. A digest over a subset would let a build keep a
/// row whose stored value it no longer agrees with — exactly the carry-forward
/// staleness `EdgeTuple`'s own doc comment refuses.
#[cfg(feature = "parse")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct RowSetDigest {
    rows: u64,
    lo: u64,
    hi: u64,
}

/// Domain separation for [`RowSetDigest`]'s second hash.
///
/// Any value works as long as it is not the empty prefix; this one is
/// arbitrary. It is written into the hasher ahead of the identity, so `hi` is
/// the same PRF as `lo` over a different message rather than a transformation
/// of `lo` — a second 64 bits of entropy, not a second view of the first.
#[cfg(feature = "parse")]
const ROW_DIGEST_SALT: u64 = 0x9E37_79B9_7F4A_7C15;

#[cfg(feature = "parse")]
impl RowSetDigest {
    /// Fold one row's identity into the digest.
    fn absorb<T: std::hash::Hash>(&mut self, identity: &T) {
        self.rows = self.rows.wrapping_add(1);
        self.lo = self.lo.wrapping_add(identity_digest(identity));
        self.hi = self
            .hi
            .wrapping_add(identity_digest(&(ROW_DIGEST_SALT, identity)));
    }

    /// The three columns as SQLite stores them.
    ///
    /// SQLite has no unsigned integer type, so the same two's-complement
    /// round trip the extraction cache uses for its content hashes.
    fn to_columns(self) -> [i64; 3] {
        [self.rows as i64, self.lo as i64, self.hi as i64]
    }

    fn from_columns(rows: i64, lo: i64, hi: i64) -> Self {
        Self {
            rows: rows as u64,
            lo: lo as u64,
            hi: hi as u64,
        }
    }
}

/// Bucket `count` identities by digest, chaining collisions.
///
/// Returns `(buckets, chain)`: `buckets[digest]` is the newest index with that
/// digest and `chain[index]` the next one, or [`NO_MORE_IN_BUCKET`].
///
/// It takes the identity rather than a digest so that [`identity_digest`] is
/// the one function that decides how anything is bucketed. The alternative —
/// each caller digesting its own way on the way in — is a structure that can be
/// built under one rule and searched under another, and the symptom of that is
/// not a crash but a build that silently rewrites every row.
///
/// `identity_of` returns `None` for an index that is not part of this
/// generation. That index is in no bucket at all, so nothing can match it.
#[cfg(feature = "parse")]
fn bucket_identities<T: std::hash::Hash>(
    count: usize,
    identity_of: impl Fn(usize) -> Option<T>,
) -> (std::collections::HashMap<u64, u32>, Vec<u32>) {
    let mut buckets: std::collections::HashMap<u64, u32> =
        std::collections::HashMap::with_capacity(count);
    let mut chain: Vec<u32> = vec![NO_MORE_IN_BUCKET; count];
    for index in 0..count {
        let Some(identity) = identity_of(index) else {
            continue;
        };
        let digest = identity_digest(&identity);
        let index = index as u32;
        chain[index as usize] = buckets.insert(digest, index).unwrap_or(NO_MORE_IN_BUCKET);
    }
    (buckets, chain)
}

/// Consume the one candidate that *is* this row, and say whether there was one.
///
/// The bucket narrows the search; this comparison decides it. A digest is a
/// filter and never an answer, so every candidate a bucket offers is compared
/// field by field, and a collision merely costs a comparison that fails. The
/// candidate is then marked, which is what makes the whole structure a multiset
/// rather than a set: a row that occurs three times is three candidates, and the
/// three live rows claim them one at a time.
///
/// `identity_of` returns `None` for an index that is not part of this
/// generation. Those are unreachable through the buckets anyway — nothing put
/// them there — and the check is kept so that the two are one statement apart
/// and cannot drift into disagreeing.
#[cfg(feature = "parse")]
fn claim_matching_candidate<T: std::hash::Hash + PartialEq>(
    buckets: &std::collections::HashMap<u64, u32>,
    chain: &[u32],
    matched: &mut [bool],
    live: &T,
    identity_of: impl Fn(usize) -> Option<T>,
) -> bool {
    let mut cursor = buckets
        .get(&identity_digest(live))
        .copied()
        .unwrap_or(NO_MORE_IN_BUCKET);
    while cursor != NO_MORE_IN_BUCKET {
        let index = cursor as usize;
        cursor = chain[index];
        if matched[index] {
            continue;
        }
        let Some(candidate) = identity_of(index) else {
            continue;
        };
        if candidate == *live {
            matched[index] = true;
            return true;
        }
    }
    false
}

/// The identity of one resolved edge, as `edge_rows` stores it.
///
/// The one owner: `save_generation_with_metadata` calls this to decide what to
/// write and again to write it, so those two passes cannot come to disagree
/// about which rows they mean.
///
/// `kind_labels` is the interned `format!("{:?}", kind)` of every kind in the
/// generation. Formatting per *edge* instead is 102,083 heap allocations held
/// for the length of the write, for a value that takes one of a dozen values.
#[cfg(feature = "parse")]
fn edge_tuple_ref<'a>(
    edge: devmap_resolve::interned::EdgeRef<'a>,
    kind_labels: &'a std::collections::HashMap<EdgeKind, String>,
    source_file_id: u32,
    target_file_id: u32,
) -> EdgeTuple<'a> {
    EdgeTuple {
        source_file_id,
        target_file_id,
        source_symbol: std::borrow::Cow::Borrowed(edge.source_symbol),
        target_symbol: std::borrow::Cow::Borrowed(edge.target_symbol),
        edge_kind: std::borrow::Cow::Borrowed(kind_labels[&edge.edge_kind].as_str()),
        // Compared by bit pattern, which is what SQLite stores and what the read
        // path compares. `f64` has no `Eq`, and rounding the key would let two
        // rows the reader can tell apart share one.
        confidence: edge.confidence.persist_real().to_bits(),
        // The evidence tier, so the read path does not have to guess it back out
        // of the row's file layout. NULL only for an edge built without a
        // resolution at all, which the resolver never produces —
        // `ResolvedEdge::new` takes one — and which the read path therefore
        // reports as `ResolutionSource::Reconstructed`.
        resolution: edge.resolution.map(|resolution| {
            std::borrow::Cow::Borrowed(crate::edge_index::resolution_kind_label(resolution))
        }),
        // How many candidates the ambiguous rung actually weighed, which since
        // `AMBIGUOUS_FANOUT_CAP` is no longer the number of rows this site
        // produces. NULL for every other rung: a resolution that names one
        // target has no candidate list, and writing 1 there would make a certain
        // edge look like a one-candidate ambiguity.
        candidate_total: crate::edge_index::ambiguous_candidate_total(edge.resolution),
    }
}

#[cfg(feature = "parse")]
#[allow(dead_code)]
fn edge_tuple<'a>(
    edge: &'a ResolvedEdge,
    kind_labels: &'a std::collections::HashMap<EdgeKind, String>,
    source_file_id: u32,
    target_file_id: u32,
) -> EdgeTuple<'a> {
    edge_tuple_ref(
        devmap_resolve::interned::EdgeRef::from_resolved(edge),
        kind_labels,
        source_file_id,
        target_file_id,
    )
}

/// The same identity for one row of the unresolved-call ledger.
///
/// Three of the six fields are ids since v22, which is what the row stores.
/// The two long ones went that way — a reason averages 130 bytes and a path 40
/// — so a live row read back for comparison costs three integers instead of
/// three strings, and the digest folded into `generation_file_digests` hashes
/// twenty-odd bytes a row instead of two hundred and seventy.
///
/// The ids are only an identity because `unresolved_texts` and `paths` are both
/// `AUTOINCREMENT`: an id never comes back meaning different text, so two
/// digests taken generations apart are comparable.
#[cfg(feature = "parse")]
#[derive(PartialEq, Eq, Hash)]
struct UnresolvedTuple<'a> {
    source_file_id: u32,
    source_symbol: std::borrow::Cow<'a, str>,
    callee_name: std::borrow::Cow<'a, str>,
    reason_id: i64,
    classification_id: i64,
    receiver: Option<std::borrow::Cow<'a, str>>,
}

/// Row counts recorded in `generation_intel_meta` for a committed v44 generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PrecomputedIntelMeta {
    pub god_nodes_total: usize,
    pub import_cycles_total: usize,
    pub file_coupling_total: usize,
}

/// Lightweight node projection returned by SQLite-pushed Cypher queries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CypherNodeRow {
    pub id: String,
    pub name: String,
    pub path: String,
    pub kind: String,
}

/// Lightweight edge projection returned by SQLite-pushed Cypher queries.
///
/// One row stands for every stored edge sharing `(a.id, b.id, relationship
/// label, confidence)`. When those edges disagree on their evidence tier the
/// row carries the smallest `(resolution_kind, resolution_source)` pair, the
/// same survivor `code_graph::graph_core` keeps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CypherEdgeRow {
    pub a: CypherNodeRow,
    pub rel_edge_kind: String,
    pub b: CypherNodeRow,
    /// `extracted`, `inferred` or `ambiguous`.
    pub confidence: &'static str,
    /// The evidence tier the confidence rests on (`ResolutionKind::label`).
    pub resolution_kind: &'static str,
    /// `stored` when the tier was read from the row, `reconstructed` when the
    /// row predates the column and the tier is a labelled guess.
    pub resolution_source: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredFile {
    pub path: String,
    pub language: String,
    pub content_hash: u64,
    pub parse_outcome: ParseOutcome,
    pub engine: ExtractionEngine,
}

impl StoredFile {
    /// Whether this file was cleanly parsed by a call-capable extractor
    /// (neither call-blind nor partial/failed/fallback).
    pub fn is_clean_call_indexed(&self) -> bool {
        matches!(self.parse_outcome, ParseOutcome::Clean)
            && !devmap_extract::model::is_call_blind(
                &self.language,
                &self.engine,
                &self.parse_outcome,
            )
    }
}

#[derive(Debug, Clone, Default)]
pub struct GenerationWriteOpts {
    /// Files whose rows must be rewritten (differential path). Empty = full rewrite of inputs.
    pub affected_paths: Vec<String>,
    /// Files known deleted from the working tree — must not remain as live nodes (N2).
    pub deleted_paths: Vec<String>,
    /// Start of measured build work, taken once the writer lock is held. The
    /// store samples it while persisting the history row, so the duration
    /// includes generation writes but not the commit; a caller that wants the
    /// prunes and the vacuum counted calls `Store::finalize_build_ms` after
    /// them. `None` remains SQL NULL rather than becoming an ambiguous
    /// numeric zero.
    pub build_started: Option<std::time::Instant>,
    /// Absolute root the sources were read from. Node paths are stored
    /// repo-relative, so without this a query process resolves them against its
    /// own working directory and every span read from elsewhere comes back
    /// empty. `None` stays NULL — "root unknown", never a wrong root.
    pub repo_root: Option<String>,
    /// Every source file discovery skipped for exceeding the size limit,
    /// stored under `coverage::GAP_OVER_LIMIT`.
    ///
    /// Whole, like `discovery_refusals`, and `None` likewise means "not
    /// measured". `save_generation_with_metadata` refuses a generation whose
    /// rows name different paths than the analysis's `over_limit_files`.
    pub over_limit: Option<Vec<DiscoveryRefusal>>,
    /// Every manifest read past an ignore rule, with the identity of its
    /// bytes, stored under `coverage::GAP_UNINDEXED_MANIFEST`.
    ///
    /// Whole, like `discovery_refusals`. `None` means this writer did not run
    /// the manifest pass and stores no row, so the next build that does finds
    /// the inventory different and resolves again rather than trusting it.
    pub unindexed_manifests: Option<Vec<DiscoveryRefusal>>,
    /// Every path discovery refused for this generation, with its verdict.
    ///
    /// The whole inventory, not a delta: the generation stores what it could
    /// not read, and `discovery_refused_files` is `COUNT(*)` over these rows.
    /// The daemon's incremental drain, which never re-walks discovery, builds
    /// it by carrying the previous generation's rows minus every path in this
    /// batch's affected set and adding what this batch was turned away from.
    ///
    /// `None` means *this writer did not measure discovery* — a caller that
    /// supplied its own corpus, which is every test and the single-file preview
    /// path — and is not the same as `Some(vec![])`, a walk that ran and
    /// refused nothing. It is the same distinction
    /// [`devmap_analyze::DiscoveryCoverage::none`] draws, and
    /// `save_generation_with_metadata` refuses a generation whose two halves
    /// disagree about which of them it is.
    pub discovery_refusals: Option<Vec<DiscoveryRefusal>>,
    /// Compare every stored row, rather than only the files whose freshly
    /// resolved rows disagree with the digest the previous generation recorded.
    ///
    /// The escape hatch for the v19 scoping, and the switch the equivalence
    /// test in `digest_scoped_delta.rs` flips to prove the two paths write the
    /// same store. It is not the same lever as an empty affected set: a full
    /// rewrite re-*extracts* every file, which is minutes, while this keeps the
    /// incremental extraction and only re-derives which stored rows are still
    /// wanted, which is the ~200 ms the scoping saves. `devmap build
    /// --verify-rows` is the caller that sets it.
    ///
    /// A full rewrite implies it — with no previous generation to have written
    /// digests, and every row of the relation being replaced, there is nothing
    /// to scope by — so callers of that path need not also set it.
    pub verify_every_row: bool,
    /// Normalized package boundaries, member prefixes, and declared inter-package
    /// dependencies to persist for this generation.
    pub package_manifests: Option<devmap_extract::PackageManifestSet>,
    /// Precomputed whole-tree architectural snapshot (layers, subsystems, file
    /// membership, and cross-subsystem edges) derived from the full merged
    /// extractions before acquiring the SQLite write transaction.
    ///
    /// Required on differential writes that carry forward untouched files
    /// (`!full_rewrite && !carry.is_empty()`), because a differential caller may
    /// pass only the freshly re-extracted slice to `save_generation_*`. When
    /// `None`, the store derives architecture from the passed `extractions` only
    /// on full rewrites or when `carry` is empty, and refuses differential writes
    /// that would otherwise silently truncate the v36 architecture tables.
    ///
    /// Any `generation_id` set on the snapshot before the transaction is ignored;
    /// the store always stamps the committed `gen_id`.
    pub architecture: Option<crate::architecture::StoredArchitecture>,
    /// Optional precomputed graph intelligence (god nodes, circular imports,
    /// and per-file coupling) supplied by a warm daemon's incremental analysis
    /// pass. When `None`, `save_generation_tx` computes it from scratch.
    pub precomputed_intel: Option<devmap_analyze::PrecomputedGraphIntel>,
    /// Optional SQLite delta reuse metadata persisted atomically alongside the
    /// committed generation (`delta_resolution_meta` + `delta_file_state`).
    pub delta_state: Option<DeltaGenerationPersist>,
}

/// Optional temporary sidecar handles passed alongside [`GenerationWriteOpts`]
/// on streaming cold/full builds so Stage 4 streams `unresolved_rows`,
/// `delta_file_state`, and `resolver_snapshot_blob` directly from disk without
/// keeping full-corpus buffers in RAM.
#[derive(Debug, Clone, Default)]
pub struct GenerationSidecars {
    /// Optional temporary file holding the pre-compressed `resolver_snapshot_blob`
    /// so cold builds do not keep the ~58 MiB buffer in memory across Stage 3/4.
    pub resolver_snapshot_file: Option<std::sync::Arc<TempBlobFile>>,
    /// Optional temporary Stage 2 sidecar holding pre-encoded `(file_path,
    /// deps_blob, unresolved_blob)` chunks for streaming `delta_file_state`
    /// inserts.
    pub streamed_delta_file_state: Option<std::sync::Arc<StreamedDeltaFileState>>,
    /// Optional Stage 2 unresolved sidecar streamed directly into
    /// `ledger_rows`, `attribution_chunks`, and
    /// `generation_summary_snapshots` without materializing
    /// `Vec<UnresolvedReference>` on the heap.
    #[cfg(feature = "parse")]
    pub streamed_unresolved: Option<std::sync::Arc<crate::reuse_cache::StreamedUnresolvedSidecar>>,
}

/// Diagnostics from the most recent `save_generation_*` call on a [`Store`],
/// recording which incremental persistence fast paths were taken vs. fallen
/// back to a full rebuild.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PersistFastPathStats {
    /// Edge and unresolved digests were computed only for affected/deleted files.
    pub scoped_digests: bool,
    /// `generation_edge_snapshots` was updated by patching the prior snapshot
    /// (header-only or `patch_files`) instead of rebuilding `GenerationEdgesBuilder`.
    pub edge_snapshot_patched: bool,
    /// `generation_summary_snapshots` was carried forward from the prior generation,
    /// and its `attribution_chunks` left open.
    pub summary_snapshot_carried: bool,
    /// The prior generation's dead list was kept without deriving what it depends on.
    pub dead_symbols_carried: bool,
    /// `generation_layers`, `generation_subsystems`, `generation_file_subsystems`,
    /// and `generation_subsystem_edges` were carried forward from the prior generation.
    pub architecture_carried: bool,
    /// `generation_god_nodes`, `generation_import_cycles`, `generation_file_coupling`,
    /// and `generation_intel_meta` were carried forward from the prior generation.
    pub intel_carried: bool,
    /// `generation_packages`, `generation_package_members`, and
    /// `generation_package_deps` were carried forward from the prior generation.
    pub packages_carried: bool,
    /// `attribution_chunks` and `generation_summary_snapshots` were streamed
    /// via `ScopedAttributionStreamBuilder` and
    /// `GenerationSummarySnapshotBuilder` from `streamed_unresolved`.
    #[serde(default)]
    pub streamed_attribution_and_summary: bool,
    /// `resolver-snapshot.bin.zst` was staged from a temp file via
    /// `GenerationSidecars::resolver_snapshot_file` instead of a heap buffer.
    #[serde(default)]
    pub streamed_resolver_snapshot_sidecar: bool,
    /// `delta_file_state`, with each file's dependencies, was streamed from
    /// `GenerationSidecars::streamed_delta_file_state`.
    #[serde(default)]
    pub streamed_delta_file_state: bool,
}

/// What one generation write spent, charged to the relation that spent it.
///
/// `persist:write` is one number, and on this repository it is 0.30 s of a
/// 1.10 s one-file incremental build. The relations under it have nothing in
/// common as fixes -- v18 put the edges and the unresolved ledger on validity
/// ranges and left the rest as full per-generation copies -- so a single span
/// cannot say which of them a build is waiting for, and the decision about the
/// next schema rung is exactly that question.
///
/// **Accumulated, not bracketed.** The node and full-text writes are
/// interleaved by construction: an FTS rowid is derived from the node ordinal
/// the same loop just produced, so separating them into two passes would mean
/// inventing a second ordinal counter and a second walk. Each field is instead
/// the sum of the spans that relation's statements were actually inside.
///
/// The consequence is that the parts **under-account** for the write by the
/// glue between them -- the transaction, the carry decision, the guards -- and
/// never over-account for it. A reader may sum them and compare the total to
/// `persist:write`; the remainder is real and unattributed, not missing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WriteBreakdown {
    /// JSON serialization: the three payload documents of every freshly
    /// written file (parse outcome, engine, extraction -- 137 MB on a cold
    /// build of this repository) and the `AnalysisSummary`. Measured as
    /// 0.92 s of a 2.96 s cold `persist:write` before it had a name.
    pub serialize: f64,
    /// `ensure_payload_id`: the identity probe and the `file_payloads` insert
    /// it falls through to.
    pub payloads: f64,
    /// The `file_rows` membership delta: the open rows read, the rows closed
    /// and the rows opened. Nothing is written for a carried file. The payload
    /// behind a fresh row is [`Self::payloads`], its JSON [`Self::serialize`].
    pub file_rows: f64,
    /// `payload_nodes`, written once per new payload.
    pub nodes: f64,
    /// `nodes_fts`, written once per new payload alongside its `payload_nodes`.
    pub fts: f64,
    /// `payload_literals`, written once per new payload. Until v28 this was
    /// the largest cost of a one-file edit (172k rows copied per retained
    /// generation on this repository) and, until it was named, most of `other`.
    pub literals: f64,
    /// The edge delta: the scan of live rows, the closes and the inserts.
    pub edges: f64,
    /// The unresolved-call ledger delta, the same three passes.
    pub unresolved: f64,
    /// `digest_rows` -- the delta of the per-file digests the *next*
    /// build scopes its two deltas by. Only the table write: computing a digest
    /// is part of the pass over the relation it describes, and is charged to
    /// `edges` and `unresolved` where the rows are.
    pub digests: f64,
    /// `generation_coverage_gaps`, including the carry-forward scan.
    pub gaps: f64,
    /// The four architecture tables (`generation_layers`, `generation_subsystems`,
    /// `generation_file_subsystems`, `generation_subsystem_edges`), whether
    /// carried from the previous generation or derived and inserted.
    pub architecture: f64,
    /// `dead_lists`, `dead_reports` and `dead_labels`.
    pub dead: f64,
    /// `build_history` and the aggregate queries it is computed from.
    pub history: f64,
    /// `tx.commit()` -- the durability the whole write is waiting for -- and the
    /// second commit that records the search-index watermark after it.
    pub commit: f64,
    /// Everything the fourteen spans above do not bracket, as a residual.
    ///
    /// Set once by [`Self::attribute_residual`] at the end of the write, as
    /// `total - (the fourteen named spans)`, so the split adds up to the write by
    /// construction rather than by anyone remembering to bracket a new
    /// statement.
    ///
    /// This is not a rounding term. It was 16% of a cold `persist:write` when
    /// it was first computed -- larger than every named span but two -- and it
    /// is 25% now, because the named spans got faster and this did not.
    ///
    /// What is in it, by reading the write rather than by measuring inside it:
    /// the `generations` insert that carries the ~1.7 MB of `AnalysisSummary`
    /// JSON (its serialization is [`Self::serialize`]; the insert itself
    /// measured ~0.4 ms), the duplicate-path scan
    /// over every extraction, the transaction and `pending_state` setup, and --
    /// on an incremental write only -- the carry-forward decision, which reads
    /// the previous generation's file rows to choose what to reuse. The one
    /// part of that with a measurement is the `AnalysisSummary` *clone* that
    /// used to precede the serialization: removing it moved `persist:write`
    /// 0.671 s to 0.623 s. The rest is unmeasured and named here as unmeasured.
    ///
    /// A span cannot cover work nobody thought to bracket; subtraction covers
    /// exactly that work and nothing else. Attribute a piece of it properly and
    /// this number should fall by that much -- which is the check that the
    /// residual is real rather than a bucket that absorbs mistakes.
    pub other: f64,
}

impl WriteBreakdown {
    /// The split as labelled spans, in the order the write incurs them.
    ///
    /// One owner for the labels: the `--json` timings and any test that names a
    /// relation read them from here, so a field added to the struct and left
    /// out of the report is a compile-time omission rather than a silent one.
    pub fn parts(&self) -> Vec<(&'static str, f64)> {
        let Self {
            serialize,
            payloads,
            file_rows,
            nodes,
            fts,
            literals,
            edges,
            unresolved,
            digests,
            gaps,
            architecture,
            dead,
            history,
            commit,
            other,
        } = *self;
        vec![
            ("serialize", serialize),
            ("payloads", payloads),
            ("file_rows", file_rows),
            ("nodes", nodes),
            ("fts", fts),
            ("literals", literals),
            ("edges", edges),
            ("unresolved", unresolved),
            ("digests", digests),
            ("gaps", gaps),
            ("architecture", architecture),
            ("dead", dead),
            ("history", history),
            ("commit", commit),
            ("other", other),
        ]
    }

    /// The fourteen bracketed spans, without the residual.
    ///
    /// Separate from [`Self::parts`] because the residual is *defined* as the
    /// total minus this, and a sum that included it would define `other` in
    /// terms of itself.
    fn charged_spans(&self) -> f64 {
        self.parts()
            .iter()
            .filter(|(label, _)| *label != "other")
            .map(|(_, secs)| secs)
            .sum()
    }

    /// Close the split against the write it describes.
    ///
    /// Called once, at the end of the write, with the wall time of the whole
    /// call. After it, `parts()` sums to `total` -- which is the property that
    /// makes the breakdown safe to optimise from: anything the named spans do
    /// not cover appears as `other` instead of vanishing.
    ///
    /// Saturating at zero. The spans are measured strictly inside the total, so
    /// a negative residual is not a slow write but a clock that went backwards,
    /// and reporting `0.0` for a span that cannot be believed is better than
    /// reporting a negative duration a caller will render.
    pub fn attribute_residual(&mut self, total: f64) {
        self.other = (total - self.charged_spans()).max(0.0);
    }
}

/// Charges the wall time it is alive for to one field of a [`WriteBreakdown`].
///
/// A guard rather than a closure taking the work, because the write path is a
/// sequence of statements interleaved with the bindings they produce: wrapping
/// a region in a closure would mean either re-indenting several hundred lines
/// or threading every binding out through a tuple. A guard costs one line at
/// the top of a block that is already there.
///
/// It charges on `Drop`, so a statement that fails is charged for the time it
/// took before failing. The alternative -- charging only on success -- would
/// leave the one build worth profiling as the one build with no profile.
///
/// Gated on `parse` because its only caller is: `save_generation_timed` is the
/// write path, which a build without grammars does not carry (see
/// [`Store::save_generation`]). With the feature off this is dead code, and
/// `cargo check -p devmap-store --no-default-features` warns about it.
/// [`WriteBreakdown`] itself stays ungated: it is public, an embedder that
/// reads a persisted map can name the type, and gating it would gate the
/// re-export too.
#[cfg(feature = "parse")]
struct Charge<'a> {
    sink: &'a mut f64,
    started: std::time::Instant,
}

#[cfg(feature = "parse")]
impl Drop for Charge<'_> {
    fn drop(&mut self) {
        *self.sink += self.started.elapsed().as_secs_f64();
    }
}

#[cfg(feature = "parse")]
fn charge(sink: &mut f64) -> Charge<'_> {
    Charge {
        sink,
        started: std::time::Instant::now(),
    }
}

/// Per name: its sites, and whether the per-name cap cut them.
pub type UnresolvedSitesByName = BTreeMap<String, (Vec<UnresolvedSiteRow>, bool)>;

/// One unresolved call site, as [`Store::unresolved_sites_naming`] returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedSiteRow {
    pub source_file: String,
    pub source_symbol: String,
    /// The receiver expression as written, when the call had one.
    pub receiver: Option<String>,
    /// The ledger's own class: `uninferred_receiver`, `unresolved`,
    /// `external`, … — why the resolver did not bind it.
    pub classification: String,
    /// The name the site calls. Equal to the map key for a by-name read;
    /// carried because a by-caller read is keyed by the caller instead.
    pub callee_name: String,
}

/// Which ledger column a keyed read matches its keys against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LedgerKey {
    Callee,
    SourceSymbol,
    SourceFile,
}

/// One committed build, as recorded by [`Store::build_history`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildHistoryRow {
    pub generation_id: u32,
    pub built_at: i64,
    pub head_sha: String,
    pub files: u64,
    pub symbols: u64,
    pub edges: u64,
    pub dead_confident: u64,
    pub dead_ambiguous: u64,
    pub parse_failed: u64,
    pub languages_covered: u64,
    pub build_ms: Option<u64>,
    pub db_bytes: u64,
    pub subsystem_cycles: Option<u64>,
    pub boundary_violations: Option<u64>,
    pub cross_subsystem_edges: Option<u64>,
}

/// What [`Store::vacuum_if_needed`] did, and what it saw when it decided.
///
/// Returned rather than discarded because "declined to reclaim" and "reclaimed
/// nothing" leave an identical database behind, and telling them apart is the
/// difference between a healthy store and one growing forever. That is not
/// hypothetical: a stale freelist read made this function decline eight builds
/// in a row while a third of the file was free.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VacuumOutcome {
    pub freelist_before: i64,
    pub page_count_before: i64,
    pub action: VacuumAction,
    /// The WAL checkpoint that decides whether the reclaim reached the file.
    ///
    /// K2: `PRAGMA incremental_vacuum` truncates the database, and in WAL mode
    /// that truncation is a WAL frame like any other — it does not touch the
    /// main file until a checkpoint folds it back. `vacuum_if_needed`
    /// checkpointed only *before* reading the page accounting, so the reclaim
    /// ran, reported pages, and left the file exactly as large as it found it:
    /// measured at 42% freelist, unchanged file size across eight builds, and a
    /// 109 MB WAL.
    ///
    /// `None` means the checkpoint could not be run at all. A `busy` other than
    /// zero means an active reader held the WAL and the truncation is still
    /// pending — the build reports that rather than discarding it, because
    /// "reclaimed and the file shrank" and "reclaimed and nothing moved" are
    /// otherwise indistinguishable from the outside.
    pub checkpoint: Option<WalCheckpointResult>,
    /// Free pages this call actually returned to the end of the file.
    ///
    /// Counted, not assumed. `PRAGMA incremental_vacuum(N)` frees **one page
    /// per row stepped**, and rusqlite 0.31's `execute_batch` steps exactly
    /// once (`lib.rs::execute_batch`: `stmt.step()?`, then straight to the
    /// tail) — so the pragma freed a single page per build while the action
    /// beside it reported the 65,536 it had been asked for. Measured on the
    /// live 701 MB store: four consecutive builds moved the freelist 116,116 ->
    /// 116,045 and the file never left 701 MB. Fully stepping the same pragma
    /// on a copy took the freelist to 49,545 and the file to 429 MB in 4.5 s.
    ///
    /// Carrying the count is what makes the difference visible: a request and a
    /// result that print identically cannot be told apart from a log.
    pub pages_freed: i64,
}

impl VacuumOutcome {
    /// Free pages as a percentage of the file when the decision was made.
    pub fn freelist_ratio(&self) -> f64 {
        if self.page_count_before <= 0 {
            return 0.0;
        }
        self.freelist_before as f64 / self.page_count_before as f64
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VacuumAction {
    /// Below the threshold; nothing worth reclaiming.
    Declined,
    /// Bounded reclaim, asked to move up to `requested` free pages.
    ///
    /// `requested` is the ceiling, not the result: read
    /// [`VacuumOutcome::pages_freed`] for what actually moved. The two were
    /// conflated, and printing the request as though it were the outcome is how
    /// a one-page reclaim reported `incremental(65536 pages)` for four builds
    /// running while the file never shrank.
    Incremental { requested: i64 },
    /// Whole-file rewrite that also converts a legacy store to incremental
    /// mode, so this is the last time that store pays for one.
    FullConverting,
    /// Whole-file rewrite that took out what earlier extractors had stored.
    /// Once per store and withholding rule.
    CleanedOlderText,
}

impl std::fmt::Display for VacuumAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Declined => write!(f, "declined"),
            Self::Incremental { requested } => write!(f, "incremental(<={requested} pages)"),
            Self::FullConverting => write!(f, "full+convert"),
            Self::CleanedOlderText => write!(f, "full, older text taken out"),
        }
    }
}

/// Refuse a confidence threshold that no comparison can evaluate.
///
/// `min_confidence` is compared two ways in this file — in SQL for the
/// file-scoped query, and in Rust for the cached whole-generation one — and on
/// NaN they disagree completely rather than at a boundary: Rust admits every
/// edge, SQLite admits none. Whichever answered, the caller could not tell that
/// the filter had not run, because an empty edge list is also what a real
/// filter returns.
///
/// Refused rather than clamped or defaulted. NaN means the caller does not know
/// what it is asking for, and picking a threshold on its behalf publishes a
/// number nobody chose. Infinities are left alone: `>= inf` and `>= -inf` are
/// degenerate but both implementations agree on them, and so is any finite
/// value outside 0.0..=1.0 — an empty answer there is a filter that ran and
/// matched nothing, which is a real result.
/// A `usize` row cap as SQLite's `LIMIT` reads it.
///
/// SQLite takes `LIMIT` as a signed 64-bit value and treats a **negative** one
/// as *unbounded*. `limit as i64` therefore inverts the request for every
/// `usize` at or above `2^63`: `usize::MAX as i64` is `-1`, so a caller asking
/// for the largest cap it can name got no cap at all. Clamping keeps it a cap
/// — the largest one SQLite can express — and a caller that wanted everything
/// still gets everything.
///
/// One owner for the rule. Four bounded readers each carried their own copy of
/// this clamp and a fifth, `latest_unresolved`, was written without it; that is
/// the shape a shared helper exists to prevent.
/// What a WAL sidecar's link count says about it, read from an open handle.
#[derive(Debug, PartialEq, Eq)]
enum SidecarLinks {
    /// The ordinary case: one name, this one.
    Single,
    /// Deleted after it was opened — SQLite removes `-wal` when the last
    /// writer connection closes, so a reader racing a committing build sees
    /// this. It is the missing-sidecar case, and refusing it failed reads
    /// exactly while a build committed (`queries_succeed_while_a_build_is_committing`).
    Unlinked,
    /// A second name for the same inode: the alias the check exists to refuse,
    /// because WAL and writer ownership could then diverge.
    Aliased,
}

fn sidecar_links(count: u64) -> SidecarLinks {
    match count {
        0 => SidecarLinks::Unlinked,
        1 => SidecarLinks::Single,
        _ => SidecarLinks::Aliased,
    }
}

#[cfg(test)]
#[path = "db/tests/sidecar_link_tests.rs"]
mod sidecar_link_tests;

fn sqlite_limit(limit: usize) -> i64 {
    limit.min(i64::MAX as usize) as i64
}

fn stored_symbol_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredSymbol> {
    let name: String = row.get(0)?;
    let path: String = row.get(3)?;
    let (span_start, span_end) = checked_span(&path, &name, row.get(4)?, row.get(5)?)?;
    Ok(StoredSymbol {
        name,
        qualified_name: row.get(1)?,
        kind: row.get(2)?,
        path,
        span_start,
        span_end,
        is_exported: row.get::<_, i64>(6)? != 0,
        content_hash: row.get::<_, i64>(7)? as u64,
    })
}

fn append_narrowing(sql: &mut String, params: &mut Vec<Box<dyn ToSql>>, filter: &KeywordNarrowing) {
    append_paths(sql, params, &filter.paths);
    append_languages(sql, params, &filter.languages);
    append_kinds(sql, params, &filter.kinds);
}

/// Segment-boundary prefix, the same rule as `scope::under_prefix`: `frontend`
/// admits `frontend/app.tsx` and a file named `frontend`, never `frontend2/`.
fn append_paths(sql: &mut String, params: &mut Vec<Box<dyn ToSql>>, paths: &[String]) {
    if paths.is_empty() {
        return;
    }
    sql.push_str(" AND (");
    for (index, path) in paths.iter().enumerate() {
        if index > 0 {
            sql.push_str(" OR ");
        }
        sql.push_str("(p.path = ? OR substr(p.path, 1, length(?) + 1) = (? || '/'))");
        params.push(Box::new(path.clone()));
        params.push(Box::new(path.clone()));
        params.push(Box::new(path.clone()));
    }
    sql.push(')');
}

fn append_languages(sql: &mut String, params: &mut Vec<Box<dyn ToSql>>, languages: &[String]) {
    if languages.is_empty() {
        return;
    }
    sql.push_str(" AND lower(f.language) IN (");
    for (index, language) in languages.iter().enumerate() {
        if index > 0 {
            sql.push_str(", ");
        }
        sql.push('?');
        params.push(Box::new(language.clone()));
    }
    sql.push(')');
}

fn append_kinds(sql: &mut String, params: &mut Vec<Box<dyn ToSql>>, kinds: &[String]) {
    if kinds.is_empty() {
        return;
    }
    sql.push_str(" AND n.kind IN (");
    for (index, kind) in kinds.iter().enumerate() {
        if index > 0 {
            sql.push_str(", ");
        }
        sql.push('?');
        params.push(Box::new(kind.clone()));
    }
    sql.push(')');
}

/// The literal sites of one generation, as `l`, under the file row `r` that
/// brings each payload into it. Binds the generation with the first `?`; a
/// caller adds `JOIN paths p ON p.id = r.file_id` for the path.
pub(crate) const LITERAL_SITES: &str = "literal_rows l
     JOIN file_rows r ON r.payload_id = l.payload_id
     JOIN generations g
       ON g.id = ? AND g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)";

/// The payload of the file at path `?2` in generation `?1`.
pub(crate) const FILE_PAYLOAD_IN: &str = "SELECT r.payload_id FROM paths p
       JOIN file_rows r ON r.file_id = p.id
        AND ?1 >= r.valid_from AND (r.valid_to IS NULL OR ?1 < r.valid_to)
      WHERE p.path = ?2";

/// The payload a `nodes_fts` rowid names, as SQL. Decodes
/// [`Store::fts_rowid`]; the test beside it holds the literal to
/// [`crate::schema::NODE_ORD_BITS`].
pub(crate) const FTS_PAYLOAD_SQL: &str = "(nodes_fts.rowid >> 24)";

/// The symbol's place in its payload, as SQL: the other half of
/// [`FTS_PAYLOAD_SQL`].
pub(crate) const FTS_ORD_SQL: &str = "(nodes_fts.rowid & 16777215)";

/// The payload an `ask_fts` rowid names, as SQL.
pub(crate) const ASK_FTS_PAYLOAD_SQL: &str = "(ask_fts.rowid >> 24)";

/// The symbol's place in its payload for `ask_fts`, as SQL.
pub(crate) const ASK_FTS_ORD_SQL: &str = "(ask_fts.rowid & 16777215)";

/// The payload an `ask_body_fts` rowid names, as SQL.
pub(crate) const ASK_BODY_FTS_PAYLOAD_SQL: &str = "(ask_body_fts.rowid >> 24)";

/// The symbol's place in its payload for `ask_body_fts`, as SQL.
pub(crate) const ASK_BODY_FTS_ORD_SQL: &str = "(ask_body_fts.rowid & 16777215)";

/// Options controlling `Store::ask_fts_candidates`.
#[derive(Debug, Clone, Default)]
pub struct AskFtsOptions<'a> {
    /// When `Some`, restricts candidates, BM25 IDF scoring, and term-presence
    /// probes to symbols in the given repository-relative paths.
    pub allowed_paths: Option<&'a std::collections::HashSet<String>>,
    /// When `Some`, restricts candidates, `total_matches`, `scoped_symbols`,
    /// term-presence probes, and `doc_freqs` to symbols whose `kind` is in the set.
    pub allowed_kinds: Option<&'a std::collections::HashSet<String>>,
    /// When `true`, restricts FTS5 matching, BM25 scoring, and term-presence
    /// probes to `name` and `qualified_name` columns (ignoring `docstring`).
    pub names_only: bool,
    /// When `true` (stacked worktree delta merging), populates `doc_freqs` and
    /// `avg_doc_len` so delta candidates can be scored on the same BM25 scale.
    pub need_bm25_stats: bool,
}

/// Lightweight per-generation kind summary used to validate requested kinds
/// and populate `ScopeReport` counts without loading symbol rows.
#[derive(Debug, Clone)]
pub struct GenerationKindStats {
    /// Distinct symbol kinds present in the path/language scope (or whole
    /// generation when `allowed_paths` is `None`).
    pub present_kinds: BTreeSet<String>,
    /// Total symbol count across the whole generation.
    pub total_symbols: u32,
    /// Distinct files with at least one symbol across the whole generation.
    pub total_symbol_files: u32,
    /// Symbol count matching both `allowed_paths` (if any) and `allowed_kinds` (if any).
    pub scoped_symbols: u32,
    /// Distinct files containing at least one symbol matching both
    /// `allowed_paths` (if any) and `allowed_kinds` (if any).
    pub scoped_kind_files: u32,
    /// Analysis disclosure for the generation, if available.
    pub analysis: Option<AnalysisDisclosure>,
}

/// One candidate symbol returned by `ask_fts` BM25 seeding.
#[derive(Debug, Clone)]
pub struct AskFtsCandidate {
    pub symbol: StoredSymbol,
    /// Positive lexical relevance score (higher is better).
    pub score: f32,
    /// Pre-tokenized `name` terms from `ask_fts`.
    pub name_tokens: String,
    /// Pre-tokenized `qualified_name` terms from `ask_fts`.
    pub qualified_name_tokens: String,
    /// Pre-tokenized `docstring` terms from `ask_fts`.
    pub docstring_tokens: String,
    /// Pre-tokenized bounded symbol `body` terms from `ask_body_fts`.
    pub body_tokens: String,
}

/// Candidate page and corpus-level term presence returned by `ask_fts`.
#[derive(Debug, Clone)]
pub struct AskFtsPage {
    pub generation: u32,
    pub total_matches: u32,
    pub corpus_symbols: u32,
    pub scoped_symbols: u32,
    pub candidates: Vec<AskFtsCandidate>,
    pub repo_root: Option<String>,
    pub analysis: Option<AnalysisDisclosure>,
    /// Subset of `coverage_probe_terms` present in at least one in-scope
    /// symbol of the generation.
    pub present_terms: BTreeSet<String>,
    /// Document frequencies in the base generation for the queried terms,
    /// together with total document count and average document length, used
    /// when merging stacked worktree delta candidates on the same BM25 scale.
    pub doc_freqs: std::collections::HashMap<String, f64>,
    pub avg_doc_len: f64,
}

fn distinct_kinds(
    conn: &Connection,
    generation: u32,
    filter: &KeywordNarrowing,
) -> Result<BTreeSet<String>> {
    let mut sql = String::from(
        "SELECT DISTINCT n.kind FROM generation_nodes n
         JOIN paths p ON p.id = n.file_id
         JOIN generation_files f
           ON f.generation_id = n.generation_id AND f.file_id = n.file_id
         WHERE n.generation_id = ?",
    );
    let mut params: Vec<Box<dyn ToSql>> = vec![Box::new(i64::from(generation))];
    append_paths(&mut sql, &mut params, &filter.paths);
    append_languages(&mut sql, &mut params, &filter.languages);
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
        row.get::<_, String>(0)
    })?;
    let mut present = BTreeSet::new();
    for row in rows {
        present.insert(row?);
    }
    Ok(present)
}

/// `?` placeholders, in order: generation (bound by [`LITERAL_SITES`]), then the
/// value.
///
/// Exact is equality. Otherwise the value contains the query anywhere:
/// `instr` rather than `LIKE`, so `%` and `_` are text and the comparison is
/// case-sensitive, as `str::contains` is. A prefix-only match missed a CSS
/// custom property `--sky-time` asked for as `sky-time`.
fn literal_predicate(generation: u32, query: &str, exact: bool) -> (String, Vec<Box<dyn ToSql>>) {
    let params: Vec<Box<dyn ToSql>> =
        vec![Box::new(i64::from(generation)), Box::new(query.to_string())];
    // Over the dictionary, so each distinct value is compared once and the rows
    // are reached by its id.
    let predicate = if exact {
        "l.value_id = (SELECT v.id FROM literal_values v WHERE v.text = ?)"
    } else {
        "l.value_id IN (SELECT v.id FROM literal_values v WHERE instr(v.text, ?) > 0)"
    };
    (predicate.to_string(), params)
}

/// The stored byte span of a symbol row, or a refusal naming the row.
///
/// S-11: three readers decoded the same two columns and two of them disagreed
/// with the third. `search_symbols` errored on a corrupt span while
/// `all_symbols` and `latest_clone_candidates` clamped it with `.max(0)` and
/// published `0..0` — a span that looks real, points at the top of the file,
/// and is indistinguishable from a zero-length symbol at offset 0. One corrupt
/// row therefore made `search` fail closed and the other two lie, which is the
/// exact shape "a check that could not run must not answer like one that ran"
/// exists to forbid. The loud policy wins: a span is a byte range into a file,
/// a negative start or an end before the start is not one, and a fabricated
/// range is worse than a refusal that names the symbol.
fn checked_span(path: &str, name: &str, start: i64, end: i64) -> Result<(usize, usize)> {
    let corrupt = || {
        refusal(format!(
            "stored span for symbol {name:?} in {path} is not a byte range: \
             span_start={start}, span_end={end}"
        ))
    };
    if end < start {
        return Err(corrupt());
    }
    let start = usize::try_from(start).map_err(|_| corrupt())?;
    let end = usize::try_from(end).map_err(|_| corrupt())?;
    Ok((start, end))
}

/// Decode the two `generation_files` columns that record how a file was read.
///
/// One owner: [`Store::latest_file`] and the `build_history` parse-failure
/// count both need them, and a quiet decode in either would report a store
/// fault as a fact about the code.
fn decode_stored_outcome(
    path: &str,
    parse_json: &str,
    engine_json: &str,
) -> Result<(ParseOutcome, ExtractionEngine)> {
    let parse_outcome = serde_json::from_str(parse_json).map_err(|error| {
        refusal(format!(
            "stored parse outcome for {path} is invalid: {error}"
        ))
    })?;
    let engine = serde_json::from_str(engine_json).map_err(|error| {
        refusal(format!(
            "stored extraction engine for {path} is invalid: {error}"
        ))
    })?;
    Ok((parse_outcome, engine))
}

/// Is a stored row a parse failure?
///
/// The same rule `devmap_extract::model::Extraction::is_parse_failure` applies
/// in memory, asked of the two columns that carry it. Rehydrating the whole
/// payload to call the canonical method would mean deserializing every
/// extraction in the generation — measured at 198 MiB on one corpus — to answer
/// a yes/no question, so the *rule* is restated over the stored fields and
/// `the_stored_parse_failure_rule_matches_the_canonical_classifier` fails if
/// the two ever disagree on a real corpus.
#[cfg(feature = "parse")]
fn stored_is_parse_failure(outcome: &ParseOutcome, engine: &ExtractionEngine) -> bool {
    matches!(outcome, ParseOutcome::Failed { .. })
        && !matches!(engine, ExtractionEngine::NotApplicable { .. })
}

/// The FTS5 `MATCH` expression for a user's search string, or an error naming
/// why the store cannot express it.
///
/// The rule is that the *whole* input is one quoted prefix phrase, so FTS5
/// operators, column filters, parentheses, wildcards and hyphens stay data
/// rather than becoming syntax. Doubling interior quotes is the FTS5 escape.
///
/// **An interior NUL breaks that rule, and the escape cannot fix it.** SQLite
/// hands the MATCH argument to FTS5's parser as a C string, so `"alpha\0beta"*`
/// is parsed as `"alpha` — the closing quote is beyond the terminator. The
/// observable result was `unterminated string` raised from inside SQLite: a
/// query surface leaking a parser error for an input the caller was entitled to
/// pass. Silently truncating at the NUL is worse — the search would then run on
/// a prefix of what was asked and report the answer as if it had run on all of
/// it. So the store refuses and says so.
///
/// One function rather than three copies: `search_fts`, `search_symbols` and
/// `count_search_symbols` each carried their own `replace('"', "\"\"")` and
/// their own `format!`, which is why the NUL hole existed in all three and
/// would have been closed in one.
fn fts_match_query(query: &str) -> Result<String> {
    if let Some(offset) = query.find('\0') {
        return Err(refusal(format!(
            "search query contains a NUL byte at offset {offset}; SQLite's \
             full-text parser reads the query as a C string, so no escaping \
             can carry one through"
        )));
    }
    // Each *word* is its own quoted prefix term, joined by AND — not the whole
    // input as one quoted phrase.
    //
    // A quoted FTS5 phrase requires its tokens to appear **adjacently and in
    // order** inside a single indexed column, and the indexed columns are
    // `name`, `qualified_name` and `path`. So `"optimizer AdamW step"*` asked
    // for a symbol literally *named* `optimizer AdamW step…`, which nothing is,
    // and the store answered `total: 0, truncated: false, hidden: 0` — a shape
    // indistinguishable from "this repository contains no such thing".
    //
    // Measured on this repository: `devmap_search "dead_symbols"` returned 8
    // rows and `devmap_search "dead symbols"` returned 0. Same corpus, same
    // generation, one space.
    //
    // A single-word query still produces exactly `"word"*`, byte for byte, so
    // every query that worked before produces the identical MATCH expression
    // and the identical rows.
    //
    // The quoting rule this function exists to enforce is untouched: each term
    // is quoted individually, so FTS5 operators, column filters, parentheses,
    // wildcards and hyphens inside a term stay data rather than becoming
    // syntax. `AND` is the only thing this function adds as syntax, and it adds
    // it *between* quoted terms where no user text can reach.
    // Each whitespace-separated word — and each `::`-delimited segment of a
    // qualified query (`webcontent::snapshot`, `sysload::webcontent::snapshot`,
    // `Ring::dump`) — is its own quoted prefix term, joined by AND.
    //
    // A quoted FTS5 phrase requires its tokens to appear adjacently and in
    // order inside a single column. For `"webcontent::snapshot"*`, unicode61
    // treats `:` as a separator, so it demanded `webcontent` immediately before
    // `snapshot`, missing `src-tauri/src/sysload/webcontent.rs::snapshot`
    // because the `rs` extension token sits between them. Splitting on `::`
    // turns that into `"webcontent"* AND "snapshot"*` while keeping single `:`
    // (e.g. hostile column filters like `name:Trainer`) quoted as plain data.
    let mut terms = query
        .split_whitespace()
        .flat_map(|word| word.split("::"))
        .filter(|term| !term.is_empty())
        .map(|term| format!("\"{}\"*", term.replace('"', "\"\"")))
        .peekable();
    if terms.peek().is_none() {
        // Whitespace-only (or empty / bare `::`). No term to join, and an
        // empty MATCH expression is a syntax error rather than an empty result
        // — so this keeps the exact expression the single-phrase form produced,
        // and with it whatever SQLite already did about it.
        return Ok(format!("\"{}\"*", query.replace('"', "\"\"")));
    }
    Ok(terms.collect::<Vec<_>>().join(" AND "))
}

pub fn checked_min_confidence(value: f32) -> Result<f32> {
    if value.is_nan() {
        return Err(refusal(
            "min_confidence must be a number; got NaN, which no confidence \
             comparison can evaluate"
                .to_string(),
        ));
    }
    Ok(value)
}

/// Every table and column this binary's readers and writers address by name.
///
/// S-8: this list is the schema gate, and it was narrower than the schema it
/// claimed to assert — `generation_files.grammar_version`/`analyzer_version`
/// (v8) and `generation_unresolved.classification`/`receiver` (v10/v11) were
/// missing, so a store stamped at the current version without them opened
/// clean and failed at the first *write* instead of at the gate. A gate that
/// passes a store it cannot write to is worse than no gate: it moves the
/// failure from "this store is not usable" to a mid-build error naming a
/// column.
///
/// Completeness is enforced, not asserted:
/// `the_schema_gate_names_every_column_the_current_schema_creates` builds a
/// fresh store and fails if any column of these tables is missing here, so a
/// future migration cannot add a column and silently leave the gate behind.
/// FTS5's *shadow* tables (`nodes_fts_data`, `_idx`, `_content`, `_docsize`,
/// `_config`) are deliberately absent — SQLite owns their layout and it is not
/// this crate's to assert. `nodes_fts` itself is this crate's DDL and is
/// searched by column name, so it is asserted.
/// One stored extraction payload, as `file_payloads` holds it.
///
/// A struct rather than eight positional parameters: five of the eight are
/// `&str`, so a transposed pair would compile and store an engine description
/// in the parse-outcome column. Named fields make that a compile error.
#[cfg(feature = "parse")]
struct StoredPayload<'a> {
    file_id: u32,
    content_hash: i64,
    language: &'a str,
    grammar_version: &'a str,
    analyzer_version: &'a str,
    parse_outcome_json: &'a str,
    engine_json: &'a str,
    /// The extraction as a zstd frame; see `crate::payload_codec`.
    extraction_frame: &'a [u8],
    /// `RuntimeEntryPoint` wiring, promoted out of the compressed document.
    entry_wiring_json: &'a str,
    /// [`payload_digest`] of the three documents above *as text*, before the
    /// extraction was compressed: the sixth part of the payload's identity.
    payload_digest: &'a [u8],
    /// Byte length of the source text scanned for HTTP client call sites, or
    /// `None` when source text was not available at write time.
    route_sites_bytes: Option<i64>,
}

/// Relations the current schema creates that a reader must tolerate *absent*,
/// and so that `REQUIRED_SCHEMA` deliberately does not name.
///
/// `reader_compat` arrived without a `user_version` bump, so a schema-26
/// store written before it exists lacks it — and a reader cannot create it.
/// Requiring it would make every such store unreadable by the binaries that
/// introduced the floor, the opposite of what it is for. Its absence has a
/// defined meaning instead (exact-match admission), and its *contents* are
/// validated where they are read (`Store::recorded_reader_floor`), which
/// refuses a damaged row rather than reading it as absent.
///
/// Only the relation gate's test reads this list, so it exists only in test
/// builds; a release build would otherwise warn that it is never used.
#[cfg(test)]
pub(crate) const OPTIONAL_RELATIONS: &[&str] = &[
    "reader_compat",
    "seed_rebind",
    "fts_integrity_watermark",
    "generation_analysis_meta",
    "full_text_compaction",
    "delta_resolution_meta",
    "delta_file_state",
    "delta_resolver_patches",
    "delta_patch_meta",
    "delta_patch_prior_payloads",
];

/// Serialise `ExtractedRoute::middleware` into the JSON array shape that
/// `code_graph.rs` and `api_routes.rs` consume, or `None` when no middleware
/// producer ran for this route (`None` vs `Some([])` is semantically distinct).
pub(crate) fn serialize_route_middleware(
    middleware: Option<&[devmap_extract::model::ExtractedMiddleware]>,
) -> Result<Option<String>> {
    let Some(entries) = middleware else {
        return Ok(None);
    };
    let arr: Vec<serde_json::Value> = entries
        .iter()
        .map(|entry| {
            serde_json::json!({
                "name": entry.name,
                "qualifier": entry.qualifier,
                "expression": entry.expression,
                "scope": entry.scope.label(),
            })
        })
        .collect();
    serde_json::to_string(&arr)
        .map(Some)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}

/// Compact node record read directly from `payload_nodes` + `file_rows` +
/// `file_payloads` without decoding `extraction_json`.
#[derive(Debug, Clone)]
pub struct StoredGraphNode {
    pub id: String,
    pub name: String,
    pub path: String,
    pub kind: String,
    pub language: String,
    pub span_start: usize,
    pub span_end: usize,
    pub content_hash: u64,
    pub is_exported: bool,
}

/// Compact route record read directly from `payload_routes` + `file_rows` +
/// `file_payloads` without decoding `extraction_json`.
#[derive(Debug, Clone)]
pub struct StoredGraphRoute {
    pub node_id: String,
    pub path: String,
    pub language: String,
    pub content_hash: u64,
    pub path_pattern: String,
    pub http_method: String,
    pub framework: String,
    pub span_start: usize,
    pub span_end: usize,
    pub middleware_json: Option<String>,
}

/// One indexed HTTP client call site row (or unreadable-shape marker row when
/// `url` is empty and `unreadable_count > 0`) read from `payload_route_sites`.
#[derive(Debug, Clone)]
pub struct StoredRouteSite {
    pub path: String,
    pub line: usize,
    pub url: String,
    pub verb: String,
    pub response_var: String,
    pub keys_json: String,
    pub unreadable_count: usize,
}

/// Indexed HTTP client call sites and file totals for the latest generation.
#[derive(Debug, Clone, Default)]
pub struct StoredRouteSiteScan {
    pub files_eligible: usize,
    pub source_bytes_read: u64,
    pub rows: Vec<StoredRouteSite>,
}

const REQUIRED_SCHEMA: &[(&str, &[&str])] = &[
    ("paths", &["id", "path"]),
    (
        "generations",
        &[
            "id",
            "created_at",
            "head_sha",
            "analysis_json",
            "repo_root",
            "policy_rule_set",
        ],
    ),
    (
        "generation_nodes",
        &[
            "generation_id",
            "ordinal",
            "file_id",
            "name",
            "qualified_name",
            "kind",
            "span_start",
            "span_end",
            "is_exported",
            "body_exact",
            "body_structural",
            "body_nodes",
        ],
    ),
    (
        "generation_files",
        &[
            "generation_id",
            "file_id",
            "language",
            "content_hash",
            "parse_outcome_json",
            "engine_json",
            "extraction_json",
            "grammar_version",
            "analyzer_version",
        ],
    ),
    (
        "generation_edges",
        &[
            "generation_id",
            "ordinal",
            "source_file_id",
            "target_file_id",
            "source_symbol",
            "target_symbol",
            "edge_kind",
            "confidence",
            "resolution",
            "candidate_total",
        ],
    ),
    // The v17 payload split's two base tables. They were validated only
    // transitively, through the `generation_files` view that joins them — so a
    // migration that produced the view over the wrong shape, or dropped one of
    // them, was caught by nothing until the first write. The S-8 drift test
    // iterates this list and asserts every *actual* column is required, which
    // by construction can never notice a *table* that is absent from it.
    (
        "file_payloads",
        &[
            "payload_id",
            "file_id",
            "content_hash",
            "language",
            "grammar_version",
            "analyzer_version",
            "parse_outcome_json",
            "engine_json",
            "extraction_json",
            "payload_digest",
            "entry_wiring_json",
            "route_sites_bytes",
        ],
    ),
    (
        "generation_file_rows",
        &["generation_id", "file_id", "payload_id"],
    ),
    // v18's two base tables, listed for the same reason v17's are: the views
    // above are validated through `PRAGMA table_info`, which answers for a view
    // without saying anything about what it is a view *over*. A migration that
    // built the view over the wrong shape would pass the check above and fail at
    // the first write.
    (
        "edge_rows",
        &[
            "edge_id",
            "source_file_id",
            "target_file_id",
            "source_symbol",
            "target_symbol",
            "edge_kind",
            "confidence",
            "resolution",
            "candidate_total",
            "valid_from",
            "valid_to",
        ],
    ),
    (
        "unresolved_rows",
        &[
            "unresolved_id",
            "source_file_id",
            "source_symbol",
            "callee_name",
            "reason_id",
            "classification_id",
            "receiver",
            "valid_from",
            "valid_to",
        ],
    ),
    // v22's interning pool. Listed for the reason v17's and v18's base tables
    // are: the `generation_unresolved` view joins it, and `PRAGMA table_info`
    // on a view says nothing about what the view is *over*, so a migration that
    // built the pool with the wrong columns would pass the gate and fail at the
    // first write.
    ("unresolved_texts", &["id", "text"]),
    // v47's base tables, for the same reason.
    ("symbol_texts", &["id", "text"]),
    ("symbol_text_sweep", &["singleton", "swept_at"]),
    ("ledger_text_shapes", &["id", "head", "mid", "tail"]),
    ("ledger_texts", &["id", "shape_id", "symbol_id", "file_id"]),
    ("literal_values", &["id", "text"]),
    (
        "literal_rows",
        &[
            "payload_id",
            "span_start",
            "value_id",
            "owner_id",
            "name_id",
            "line",
        ],
    ),
    (
        "clone_block_rows",
        &[
            "payload_id",
            "ord_in_file",
            "owner_id",
            "name_id",
            "block_kind",
            "span_start",
            "span_end",
            "body_exact",
            "body_structural",
            "body_nodes",
            "body_sketch",
        ],
    ),
    (
        "edge_facts",
        &[
            "edge_id",
            "source_file_id",
            "target_file_id",
            "source_id",
            "target_id",
            "edge_kind",
            "confidence",
            "resolution",
            "candidate_total",
            "valid_from",
            "valid_to",
        ],
    ),
    (
        "ledger_rows",
        &[
            "unresolved_id",
            "source_file_id",
            "source_id",
            "callee_id",
            "reason_id",
            "classification_id",
            "receiver_id",
            "valid_from",
            "valid_to",
        ],
    ),
    (
        "generation_coverage_gaps",
        &["generation_id", "gap", "path", "reason"],
    ),
    (
        "generation_edge_snapshots",
        &[
            "generation_id",
            "format_version",
            "edge_count",
            "snapshot_blob",
        ],
    ),
    (
        "generation_summary_snapshots",
        &["generation_id", "format_version", "snapshot_blob"],
    ),
    (
        "attribution_chunks",
        &[
            "chunk_id",
            "scope_kind",
            "scope_id",
            "first_callee",
            "bucket_count",
            "valid_from",
            "valid_to",
            "buckets",
        ],
    ),
    ("dead_labels", &["id", "text"]),
    ("dead_lists", &["generation_id", "list_id"]),
    (
        "dead_reports",
        &[
            "list_id",
            "ordinal",
            "file_id",
            "symbol_name",
            "confidence",
            "is_exempt",
            "exemption_reason_id",
            "evidence_sites",
            "evidence_path_id",
            "evidence_byte",
            "test_reachability_id",
            "test_caller_count",
        ],
    ),
    (
        "generation_scoped_attribution_buckets",
        &[
            "generation_id",
            "scope_kind",
            "scope_id",
            "callee_name",
            "sites_json",
            "overflow_count",
        ],
    ),
    (
        "generation_intel_meta",
        &[
            "generation_id",
            "god_nodes_total",
            "import_cycles_total",
            "file_coupling_total",
        ],
    ),
    (
        "generation_god_nodes",
        &[
            "generation_id",
            "file_id",
            "id",
            "degree",
            "fan_in",
            "fan_out",
            "body_nodes",
            "byte_span",
        ],
    ),
    (
        "generation_import_cycles",
        &["generation_id", "ordinal", "length", "nodes_json"],
    ),
    (
        "generation_file_coupling",
        &[
            "generation_id",
            "path",
            "fan_in",
            "call_fan_in",
            "symbol_count",
            "total_body_nodes",
            "total_symbol_bytes",
        ],
    ),
    (
        "generation_status_summary",
        &[
            "generation_id",
            "node_count",
            "edge_count",
            "edge_confidence_mismatches",
            "payload_encoding_clean",
        ],
    ),
    // v19's digest cache. Listed for the same reason the two above are: nothing
    // reads it but the write path, so a migration that created it with the
    // wrong columns would be caught by nothing until a build tried to record a
    // digest — and a build that cannot record one silently loses the scoping
    // rather than failing, which is the worst way for this table to be wrong.
    (
        "generation_file_digests",
        &[
            "generation_id",
            "file_id",
            "edge_rows",
            "edge_lo",
            "edge_hi",
            "unresolved_rows",
            "unresolved_lo",
            "unresolved_hi",
        ],
    ),
    (
        "generation_unresolved",
        &[
            "generation_id",
            "ordinal",
            "source_file",
            "source_symbol",
            "callee_name",
            "reason",
            "classification",
            "receiver",
        ],
    ),
    (
        "generation_dead_symbols",
        &[
            "generation_id",
            "ordinal",
            "file_path",
            "symbol_name",
            "confidence",
            "is_exempt",
            "exemption_reason",
            "evidence_sites",
            "evidence_path",
            "evidence_byte",
            "test_reachability",
            "test_caller_count",
        ],
    ),
    (
        "generation_literals",
        &[
            "generation_id",
            "file_id",
            "line",
            "span_start",
            "value",
            "qualified_name",
            "symbol_name",
        ],
    ),
    (
        "generation_layers",
        &[
            "generation_id",
            "layer_name",
            "rank",
            "subsystem_count",
            "file_count",
        ],
    ),
    (
        "generation_subsystems",
        &[
            "generation_id",
            "subsystem_id",
            "name",
            "layer_name",
            "parent_id",
            "depth",
            "summary",
            "cohesion_score",
            "file_count",
            "symbol_count",
            "entry_points_json",
        ],
    ),
    (
        "generation_file_subsystems",
        &[
            "generation_id",
            "file_id",
            "subsystem_id",
            "layer_name",
            "is_entry_point",
        ],
    ),
    (
        "generation_subsystem_edges",
        &[
            "generation_id",
            "source_subsystem",
            "target_subsystem",
            "edge_count",
            "sample_edges_json",
        ],
    ),
    (
        "generation_packages",
        &[
            "generation_id",
            "package_id",
            "name",
            "ecosystem",
            "root_dir",
            "manifest_path",
            "is_root",
        ],
    ),
    (
        "generation_package_members",
        &["generation_id", "package_id", "member_prefix"],
    ),
    (
        "generation_package_deps",
        &[
            "generation_id",
            "package_id",
            "target_name",
            "target_package_id",
            "dep_kind",
        ],
    ),
    // v28's base tables, listed for the reason `edge_rows` is: the views above
    // are checked through `PRAGMA table_info`, which says nothing about what
    // they are views over, and a store whose payload tables had lost a column
    // would pass every check above and fail at the first write.
    (
        "payload_nodes",
        &[
            "payload_id",
            "ord_in_file",
            "name",
            "qualified_name",
            "kind",
            "span_start",
            "span_end",
            "is_exported",
            "body_exact",
            "body_structural",
            "body_nodes",
            "body_sketch",
        ],
    ),
    (
        "payload_clone_blocks",
        &[
            "payload_id",
            "ord_in_file",
            "owner_name",
            "owner_qualified_name",
            "block_kind",
            "span_start",
            "span_end",
            "body_exact",
            "body_structural",
            "body_nodes",
            "body_sketch",
        ],
    ),
    (
        "payload_literals",
        &[
            "payload_id",
            "line",
            "span_start",
            "value",
            "qualified_name",
            "symbol_name",
        ],
    ),
    (
        "payload_routes",
        &[
            "payload_id",
            "ord_in_file",
            "node_id",
            "path_pattern",
            "http_method",
            "framework",
            "span_start",
            "span_end",
            "middleware_json",
        ],
    ),
    (
        "payload_route_sites",
        &[
            "payload_id",
            "ord_in_file",
            "line",
            "url",
            "verb",
            "response_var",
            "keys_json",
            "unreadable_count",
        ],
    ),
    (
        "file_rows",
        &["row_id", "file_id", "payload_id", "valid_from", "valid_to"],
    ),
    (
        "digest_rows",
        &[
            "row_id",
            "file_id",
            "edge_rows",
            "edge_lo",
            "edge_hi",
            "unresolved_rows",
            "unresolved_lo",
            "unresolved_hi",
            "valid_from",
            "valid_to",
        ],
    ),
    (
        "extraction_cache",
        &[
            "content_hash",
            "language",
            "grammar_version",
            "analyzer_version",
            "payload_json",
            "accessed_at",
        ],
    ),
    (
        "extraction_retry",
        &[
            "content_hash",
            "language",
            "attempts",
            "last_reason",
            "updated_at",
        ],
    ),
    (
        "pending_paths",
        &["path", "queued_at", "attempts", "revision"],
    ),
    (
        "pending_state",
        &["singleton", "epoch", "revision", "repo_root"],
    ),
    (
        "breaking_file_decl_cache",
        &[
            "file_path",
            "content_sha256",
            "extractor_mode",
            "symbols_json",
        ],
    ),
    (
        "breaking_range_verdict_cache",
        &[
            "base_sha",
            "head_sha",
            "generation_id",
            "extractor_mode",
            "verdict_json",
        ],
    ),
    ("nodes_fts", &["name", "qualified_name", "path"]),
    ("nodes_fts_map", &["rowid_ref", "generation_id"]),
    ("ask_fts", &["name", "qualified_name", "docstring"]),
    ("ask_body_fts", &["body"]),
    (
        "build_history",
        &[
            "generation_id",
            "built_at",
            "head_sha",
            "files",
            "symbols",
            "edges",
            "dead_confident",
            "dead_ambiguous",
            "parse_failed",
            "languages_covered",
            "build_ms",
            "db_bytes",
            "subsystem_cycles",
            "boundary_violations",
            "cross_subsystem_edges",
        ],
    ),
];

impl Store {
    /// Whether this store's connection mutex was poisoned by an earlier panic.
    pub fn is_poisoned(&self) -> bool {
        self.conn.is_poisoned()
    }

    /// Page cache for a write connection, in KiB (negative = KiB, per SQLite).
    ///
    /// 64 MiB against SQLite's 2 MiB default. A generation write is a bulk
    /// insert that revisits index pages across the whole file — at 2 MiB the
    /// working set does not fit and the same pages are read, evicted and read
    /// again for the length of the transaction.
    /// Page size a store created by this code uses. See the pragma in
    /// `configure_connection` for the measurements behind it.
    ///
    /// Public because `devmap repair --page-size` converts an existing store to
    /// it, and a second copy of the number in the CLI is exactly the mirror that
    /// let `VACUUM_MAX_PAGES` drift.
    pub const PAGE_SIZE: i64 = 16384;

    const CACHE_SIZE_KIB: i32 = -65_536;

    /// How long any connection waits for a lock before giving up.
    ///
    /// S-7: `stored_schema_version` opens its own read-only connection and
    /// never passes through [`Self::configure_connection`], so the crate's
    /// contention policy was stated in one place and *inherited* in the other
    /// — rusqlite happens to default to the same five seconds, which is why
    /// the two agree today. An inherited default is not a policy: a
    /// dependency bump that changed it would silently give one reader a
    /// different wait from every other, and nothing would fail. Stated once
    /// and applied at both openers instead.
    const BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
    /// Bursts from hundreds of sessions must be admitted behind a temporary
    /// writer. This bounds only pending-event admission; reader timeouts stay
    /// at five seconds. Refusal remains an error the daemon must reconcile.
    const PENDING_ADMISSION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

    /// How many quarantined paths [`Store::status`] names in its degraded
    /// reason. Bounded because the reason is a one-line diagnostic, not a
    /// dump — the honest total stays in `quarantined_count`.
    pub const DEGRADED_SAMPLE: usize = 5;

    /// Names bound into one [`Store::callers_of`] statement.
    ///
    /// Each name is a bind parameter, and SQLite's `SQLITE_MAX_VARIABLE_NUMBER`
    /// is 32,766 in the bundled build — so a single generated file with more
    /// changed symbols than that made the statement unpreparable. 512 is far
    /// below that ceiling rather than adjacent to it, because the ceiling is a
    /// compile-time option of whatever SQLite the binary links, and a bound
    /// derived from it would be a bound this crate does not control.
    ///
    /// This bounds the *statement*, not the answer: `callers_of` walks every
    /// chunk and returns the union. A cap on the result would manufacture false
    /// "nothing depends on this" verdicts, which is the one thing this query
    /// must never do.
    pub const MAX_CALLER_BATCH: usize = 512;
}

#[cfg(test)]
#[cfg(feature = "parse")]
#[path = "db/tests/carry_forward_tests.rs"]
mod carry_forward_tests;

#[cfg(test)]
#[path = "db/tests/connection_tests.rs"]
mod connection_tests;

#[cfg(test)]
#[path = "db/tests/bounded_claim_tests.rs"]
mod bounded_claim_tests;

#[cfg(test)]
#[path = "db/tests/hostile_store_tests.rs"]
mod hostile_store_tests;

// Gated `unix` at the module as well as at its test: the positive control that
// ran everywhere moved to `tests/git_head_validates.rs` (it needs only the
// public API), and with the stalled-git test compiled out on Windows the
// file's `use super::*` would have nothing left to name.
#[cfg(all(test, unix))]
#[path = "db/tests/git_head_tests.rs"]
mod git_head_tests;

#[cfg(test)]
#[cfg(feature = "parse")]
#[path = "db/tests/delta_bucket_tests.rs"]
mod delta_bucket_tests;

#[cfg(test)]
#[cfg(feature = "parse")]
#[path = "db/tests/fts_watermark_tests.rs"]
mod fts_watermark_tests;

#[cfg(test)]
#[cfg(feature = "parse")]
#[path = "db/tests/payload_serialization_tests.rs"]
mod payload_serialization_tests;

#[cfg(test)]
#[path = "db/tests/symbol_identity_tests.rs"]
mod symbol_identity_tests;

#[cfg(test)]
#[cfg(feature = "parse")]
#[path = "db/tests/ledger_read_plan_tests.rs"]
mod ledger_read_plan_tests;

#[cfg(test)]
#[cfg(feature = "parse")]
#[path = "db/tests/scoped_read_tests.rs"]
mod scoped_read_tests;
