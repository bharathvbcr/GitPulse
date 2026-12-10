//! Per-repository `.devcouncil` SQLite hygiene coordinator.
//!
//! Discovers `.devcouncil/ledger.sqlite` and `.devcouncil/transcript_fts.sqlite`
//! across configured repository roots, reports their on-disk size and
//! reclaimable freelist bytes in the hygiene inventory, and performs daily
//! stamp-gated background maintenance:
//!
//! - Bounded retention for `ledger.sqlite` events and companion tables
//!   (`pulse_snapshots`, `fleet_history`, `land_identities` excluding `intent`,
//!   and removed-worktree rows in `transcript_cursors`, `reflog_watermarks`,
//!   `catch_up_state`, and `transcript_baselines`).
//! - In-place freelist reclamation (`PRAGMA incremental_vacuum` or off-IPC
//!   `VACUUM` with short `busy_timeout`) when `ledger.sqlite` dead pages exceed
//!   the retention threshold (1,024 pages and 30%). Never unlinks or swaps
//!   `ledger.sqlite` so multi-process inode identity checks remain valid.
//! - Threshold-gated atomic rebuilds of `transcript_fts.sqlite` into a staging
//!   file from live `ledger.sqlite` events and active `turn_checkpoint` entries,
//!   swapping in only when no search reader holds the database.

use crate::idle_trim::trim_sqlite_connection;
use crate::ledger::{self, transcript_fts};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// One maintenance pass per repository per this long (modeled on `workbench/retention.rs`).
pub(crate) const WINDOW: Duration = Duration::from_secs(24 * 60 * 60);
/// Minimum dead freelist pages before `ledger.sqlite` compaction triggers
/// (~4 MiB at SQLite's default 4 KiB page size).
pub(crate) const VACUUM_MIN_FREE_PAGES: i64 = 1_024;
/// Minimum freelist ratio (`free_pages / page_count`) that triggers compaction.
pub(crate) const VACUUM_MIN_FREE_RATIO_PCT: i64 = 30;
/// Short busy timeout so background hygiene defers cleanly instead of blocking
/// interactive desktop IPC or concurrent writers.
pub(crate) const SQLITE_BUSY_TIMEOUT: Duration = Duration::from_millis(200);
/// Default retention window for aged companion-table rows (`pulse_snapshots`,
/// `fleet_history`, confirmed/aborted `land_identities`).
pub(crate) const COMPANION_RETENTION_DAYS: u32 = 365;
/// Maximum rows deleted per companion table in one pass.
pub(crate) const COMPANION_PRUNE_LIMIT: i64 = 5_000;
/// Default size ceiling for `transcript_fts.sqlite` (64 MiB) before rebuild.
pub(crate) const FTS_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Default age ceiling for documents retained during a `transcript_fts.sqlite` rebuild.
pub(crate) const FTS_MAX_AGE_DAYS: u32 = 180;
/// Minimum expired/orphan document ratio (%) that triggers an FTS rebuild.
pub(crate) const FTS_ORPHAN_RATIO_PCT: u64 = 30;
/// Minimum document count before orphan-ratio triggers an FTS rebuild.
pub(crate) const FTS_MIN_DOCS_FOR_ORPHAN_REBUILD: u64 = 100;

/// Inventory row describing one per-repository `.devcouncil` SQLite store.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SqliteStoreInfo {
    pub repo_path: String,
    /// `"ledger"` or `"transcript_fts"`.
    pub store: String,
    pub path: String,
    /// Total on-disk bytes for the database and its `-wal` / `-shm` sidecars.
    pub bytes: u64,
    /// Reclaimable freelist bytes (`freelist_pages * page_size`).
    pub reclaimable_bytes: u64,
    pub page_count: u64,
    pub freelist_pages: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Tunable policy thresholds for SQLite hygiene passes.
#[derive(Debug, Clone)]
pub(crate) struct MaintenancePolicy {
    pub window: Duration,
    pub busy_timeout: Duration,
    pub vacuum_min_free_pages: i64,
    pub vacuum_min_free_ratio_pct: i64,
    pub companion_retention_days: u32,
    pub companion_prune_limit: i64,
    pub fts_max_bytes: u64,
    pub fts_max_age_days: u32,
    pub fts_orphan_ratio_pct: u64,
    pub fts_min_docs_for_orphan_rebuild: u64,
}

impl Default for MaintenancePolicy {
    fn default() -> Self {
        Self {
            window: WINDOW,
            busy_timeout: SQLITE_BUSY_TIMEOUT,
            vacuum_min_free_pages: VACUUM_MIN_FREE_PAGES,
            vacuum_min_free_ratio_pct: VACUUM_MIN_FREE_RATIO_PCT,
            companion_retention_days: COMPANION_RETENTION_DAYS,
            companion_prune_limit: COMPANION_PRUNE_LIMIT,
            fts_max_bytes: FTS_MAX_BYTES,
            fts_max_age_days: FTS_MAX_AGE_DAYS,
            fts_orphan_ratio_pct: FTS_ORPHAN_RATIO_PCT,
            fts_min_docs_for_orphan_rebuild: FTS_MIN_DOCS_FOR_ORPHAN_REBUILD,
        }
    }
}

/// Outcome of maintaining one store (`ledger.sqlite` or `transcript_fts.sqlite`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct StoreMaintenanceResult {
    pub store: String,
    pub path: String,
    pub bytes_before: u64,
    pub bytes_after: u64,
    pub rows_pruned: usize,
    pub compacted: bool,
    pub rebuilt: bool,
    pub deferred: bool,
    pub message: String,
}

/// Outcome of maintaining one repository's `.devcouncil` SQLite stores.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct RepoMaintenanceOutcome {
    pub repo_path: String,
    pub skipped_not_due: bool,
    pub stores: Vec<StoreMaintenanceResult>,
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn stamp_path(devcouncil_dir: &Path) -> PathBuf {
    let ledger = devcouncil_dir.join("ledger.sqlite");
    if ledger.exists() {
        devcouncil_dir.join("ledger.sqlite.hygiene")
    } else {
        devcouncil_dir.join("transcript_fts.sqlite.hygiene")
    }
}

/// Whether the daily window has elapsed since the last stamped attempt.
/// Missing, unreadable, or clock-set-back future stamps are treated as due.
pub(crate) fn due(stamp: &Path, now: u64, window: Duration) -> bool {
    let Some(last) = std::fs::read_to_string(stamp)
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
    else {
        return true;
    };
    let window_secs = window.as_secs();
    now >= last.saturating_add(window_secs) || last > now.saturating_add(window_secs)
}

fn write_stamp(stamp: &Path, now: u64) -> std::io::Result<()> {
    let temp = stamp.with_extension("hygiene.tmp");
    std::fs::write(&temp, now.to_string())?;
    std::fs::rename(&temp, stamp)
}

fn sqlite_total_bytes(db_path: &Path) -> u64 {
    let mut total = 0u64;
    for suffix in ["", "-wal", "-shm"] {
        let mut p = db_path.as_os_str().to_os_string();
        p.push(suffix);
        if let Ok(meta) = std::fs::symlink_metadata(PathBuf::from(p)) {
            if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn is_regular_non_symlink(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .map(|m| m.is_file() && !m.file_type().is_symlink())
        .unwrap_or(false)
}

fn is_sqlite_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    )
}

/// Read-only inspection of one SQLite store file.
fn inspect_store(repo_path: &str, store: &str, db_path: &Path) -> Option<SqliteStoreInfo> {
    if !is_regular_non_symlink(db_path) {
        return None;
    }
    let bytes = sqlite_total_bytes(db_path);
    let path_str = db_path.to_string_lossy().into_owned();
    let conn = match Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(c) => c,
        Err(e) => {
            return Some(SqliteStoreInfo {
                repo_path: repo_path.to_string(),
                store: store.to_string(),
                path: path_str,
                bytes,
                reclaimable_bytes: 0,
                page_count: 0,
                freelist_pages: 0,
                error: Some(format!("could not open read-only: {e}")),
            });
        }
    };
    let _ = conn.busy_timeout(SQLITE_BUSY_TIMEOUT);

    let read_pragmas = (|| -> Result<(u64, u64, u64), rusqlite::Error> {
        let page_count: i64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
        let freelist_count: i64 = conn.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
        let page_size: i64 = conn.query_row("PRAGMA page_size", [], |r| r.get(0))?;
        Ok((
            u64::try_from(page_count).unwrap_or(0),
            u64::try_from(freelist_count).unwrap_or(0),
            u64::try_from(page_size).unwrap_or(0),
        ))
    })();

    match read_pragmas {
        Ok((page_count, freelist_pages, page_size)) => Some(SqliteStoreInfo {
            repo_path: repo_path.to_string(),
            store: store.to_string(),
            path: path_str,
            bytes,
            reclaimable_bytes: freelist_pages.saturating_mul(page_size),
            page_count,
            freelist_pages,
            error: None,
        }),
        Err(e) => Some(SqliteStoreInfo {
            repo_path: repo_path.to_string(),
            store: store.to_string(),
            path: path_str,
            bytes,
            reclaimable_bytes: 0,
            page_count: 0,
            freelist_pages: 0,
            error: Some(format!("could not read SQLite metrics: {e}")),
        }),
    }
}

/// Inventories `.devcouncil/ledger.sqlite` and `.devcouncil/transcript_fts.sqlite`
/// for one repository strictly read-only.
pub fn inventory_repo(repo: &Path) -> Vec<SqliteStoreInfo> {
    let devcouncil = repo.join(".devcouncil");
    let Ok(meta) = std::fs::symlink_metadata(&devcouncil) else {
        return Vec::new();
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Vec::new();
    }
    let repo_path = repo.to_string_lossy().into_owned();
    let mut out = Vec::new();
    if let Some(info) = inspect_store(&repo_path, "ledger", &devcouncil.join("ledger.sqlite")) {
        out.push(info);
    }
    if let Some(info) = inspect_store(
        &repo_path,
        "transcript_fts",
        &devcouncil.join("transcript_fts.sqlite"),
    ) {
        out.push(info);
    }
    out
}

/// Inventories `.devcouncil` SQLite stores across all discovered repositories,
/// sorted largest-first by on-disk bytes.
pub fn inventory_repos(repos: &BTreeSet<PathBuf>, cancel: &AtomicBool) -> Vec<SqliteStoreInfo> {
    let mut out = Vec::new();
    for repo in repos {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        out.extend(inventory_repo(repo));
    }
    out.sort_by(|a, b| {
        b.bytes
            .cmp(&a.bytes)
            .then_with(|| a.repo_path.cmp(&b.repo_path))
            .then_with(|| a.store.cmp(&b.store))
    });
    out
}

/// Resolves the set of active `worktree_key`s for `repo`. Returns `None` if
/// worktrees cannot be listed so worktree-keyed companion tables fail closed
/// and never delete active worktree state.
fn active_worktree_keys(repo: &Path) -> Option<HashSet<String>> {
    let repo_str = repo.to_str()?;
    let infos = super::global::listed_worktrees(repo_str).ok()?;
    let mut keys = HashSet::new();
    keys.insert(ledger::transcript_key(repo));
    if let Ok(canon) = crate::engine::process::canonicalize_plain(repo) {
        keys.insert(ledger::transcript_key(&canon));
    }
    for info in infos.iter().filter(|i| !i.is_prunable) {
        let wt_path = Path::new(&info.path);
        keys.insert(ledger::transcript_key(wt_path));
        if let Ok(canon) = crate::engine::process::canonicalize_plain(wt_path) {
            keys.insert(ledger::transcript_key(&canon));
        }
    }
    Some(keys)
}

/// Checks whether freelist pages exceed both the absolute page floor and ratio threshold.
pub(crate) fn freelist_exceeds_threshold(
    page_count: i64,
    free_pages: i64,
    policy: &MaintenancePolicy,
) -> bool {
    page_count > 0
        && free_pages >= policy.vacuum_min_free_pages
        && free_pages.saturating_mul(100) / page_count >= policy.vacuum_min_free_ratio_pct
}

/// Maintains one repository's `.devcouncil/ledger.sqlite` in-place.
/// Never unlinks or replaces the file so multi-process inode checks stay valid.
fn maintain_ledger(
    repo: &Path,
    db_path: &Path,
    policy: &MaintenancePolicy,
    now_ms: u64,
) -> StoreMaintenanceResult {
    let bytes_before = sqlite_total_bytes(db_path);
    let mut result = StoreMaintenanceResult {
        store: "ledger".to_string(),
        path: db_path.to_string_lossy().into_owned(),
        bytes_before,
        bytes_after: bytes_before,
        ..StoreMaintenanceResult::default()
    };

    // Pre-check writer generation read-only before opening writable.
    let ro = match Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(c) => c,
        Err(e) => {
            result.deferred = true;
            result.message = format!("deferred: cannot open ledger read-only: {e}");
            return result;
        }
    };
    let _ = ro.busy_timeout(policy.busy_timeout);
    let stamped: i64 = match ro.pragma_query_value(None, "user_version", |r| r.get(0)) {
        Ok(v) => v,
        Err(e) if is_sqlite_busy(&e) => {
            result.deferred = true;
            result.message = "deferred: ledger busy during version check".into();
            return result;
        }
        Err(e) => {
            result.deferred = true;
            result.message = format!("deferred: cannot read ledger version: {e}");
            return result;
        }
    };
    drop(ro);
    if stamped > ledger::WRITER_VERSION {
        result.deferred = true;
        result.message = format!(
            "deferred: ledger writer generation {stamped} is newer than this build ({})",
            ledger::WRITER_VERSION
        );
        return result;
    }

    // Run bounded event retention via ledger::prune_expired first.
    if let Some(repo_str) = repo.to_str() {
        let prune = ledger::prune_expired(repo_str, Some(Instant::now() + Duration::from_secs(5)));
        result.rows_pruned += prune.deleted;
    }

    // Open a dedicated writable connection with a short busy timeout so
    // background compaction never blocks desktop IPC or concurrent writers.
    let conn = match Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(c) => c,
        Err(e) => {
            result.deferred = true;
            result.message = format!("deferred: cannot open ledger for maintenance: {e}");
            return result;
        }
    };
    let _ = conn.busy_timeout(policy.busy_timeout);

    // Prune expired / orphaned companion-table rows.
    let active_keys = active_worktree_keys(repo);
    match ledger::prune_companion_tables_on_conn(
        &conn,
        active_keys.as_ref(),
        now_ms,
        policy.companion_retention_days,
        policy.companion_prune_limit,
    ) {
        Ok(report) => {
            result.rows_pruned += report.total();
        }
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("database is locked") || msg.contains("database is busy") {
                result.deferred = true;
                result.message = "deferred: ledger locked during companion-table retention".into();
                return result;
            }
            log::warn!(
                target: "hygiene",
                "ledger companion retention skipped for {}: {msg}",
                repo.display()
            );
        }
    }

    // Inspect freelist metrics and compact when above threshold.
    let metrics = (|| -> Result<(i64, i64, i64), rusqlite::Error> {
        let page_count: i64 = conn.query_row("PRAGMA page_count", [], |r| r.get(0))?;
        let free_pages: i64 = conn.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
        let auto_vacuum: i64 = conn.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?;
        Ok((page_count, free_pages, auto_vacuum))
    })();

    let (page_count, free_pages, auto_vacuum) = match metrics {
        Ok(m) => m,
        Err(e) if is_sqlite_busy(&e) => {
            result.deferred = true;
            result.message = "deferred: ledger busy during freelist check".into();
            return result;
        }
        Err(e) => {
            result.deferred = true;
            result.message = format!("deferred: freelist check failed: {e}");
            return result;
        }
    };

    if freelist_exceeds_threshold(page_count, free_pages, policy) {
        let compact_res = if auto_vacuum == 2 {
            conn.execute_batch("PRAGMA incremental_vacuum;")
        } else {
            conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL; VACUUM;")
        };
        match compact_res {
            Ok(()) => {
                let _ = trim_sqlite_connection(&conn);
                result.compacted = true;
            }
            Err(e) if is_sqlite_busy(&e) => {
                result.deferred = true;
                result.message = "deferred: ledger busy during compaction".into();
                drop(conn);
                result.bytes_after = sqlite_total_bytes(db_path);
                return result;
            }
            Err(e) => {
                result.deferred = true;
                result.message = format!("deferred: ledger compaction failed: {e}");
                drop(conn);
                result.bytes_after = sqlite_total_bytes(db_path);
                return result;
            }
        }
    } else if result.rows_pruned > 0 {
        let _ = trim_sqlite_connection(&conn);
    }

    drop(conn);
    result.bytes_after = sqlite_total_bytes(db_path);
    result.message = if result.compacted {
        format!(
            "Compacted ledger.sqlite (pruned {} row(s), {} -> {} bytes).",
            result.rows_pruned, result.bytes_before, result.bytes_after
        )
    } else if result.rows_pruned > 0 {
        format!(
            "Pruned {} expired ledger/companion row(s).",
            result.rows_pruned
        )
    } else {
        "Healthy; no compaction needed.".into()
    };
    result
}

/// RAII cleanup guard for a staging SQLite file and its WAL/SHM sidecars.
struct StagingGuard {
    path: PathBuf,
    armed: bool,
}

impl StagingGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for StagingGuard {
    fn drop(&mut self) {
        if self.armed {
            for suffix in ["", "-wal", "-shm"] {
                let mut p = self.path.as_os_str().to_os_string();
                p.push(suffix);
                let _ = std::fs::remove_file(PathBuf::from(p));
            }
        }
    }
}

/// Maintains one repository's `.devcouncil/transcript_fts.sqlite` by rebuilding
/// into a staging file and swapping it in atomically when size, legacy schema,
/// or orphan/expired ratio exceeds policy thresholds.
fn maintain_transcript_fts(
    repo: &Path,
    db_path: &Path,
    policy: &MaintenancePolicy,
    now_ms: u64,
) -> StoreMaintenanceResult {
    let bytes_before = sqlite_total_bytes(db_path);
    let mut result = StoreMaintenanceResult {
        store: "transcript_fts".to_string(),
        path: db_path.to_string_lossy().into_owned(),
        bytes_before,
        bytes_after: bytes_before,
        ..StoreMaintenanceResult::default()
    };

    let Some(repo_str) = repo.to_str() else {
        result.deferred = true;
        result.message = "deferred: non-UTF-8 repository path".into();
        return result;
    };

    let age_ms = u64::from(policy.fts_max_age_days).saturating_mul(86_400_000);
    let cutoff_utc = ledger::ids::iso8601_utc(now_ms.saturating_sub(age_ms));

    let stats =
        match transcript_fts::inspect_fts_stats(db_path, Some(&cutoff_utc), policy.busy_timeout) {
            Ok(s) => s,
            Err(e) => {
                result.deferred = true;
                result.message = format!("deferred: cannot inspect transcript_fts: {e}");
                return result;
            }
        };

    let over_bytes = bytes_before > policy.fts_max_bytes;
    let live_turns = crate::engine::turn_checkpoint::list_turn_checkpoints(repo_str, 200)
        .map(|list| list.entries.len() as u64)
        .unwrap_or(stats.turn_docs);
    let orphan_turns = stats.turn_docs.saturating_sub(live_turns);
    let stale_docs = stats
        .expired_docs
        .saturating_add(orphan_turns)
        .min(stats.total_docs);
    let over_orphan_ratio = stats.total_docs >= policy.fts_min_docs_for_orphan_rebuild
        && stale_docs.saturating_mul(100) / stats.total_docs >= policy.fts_orphan_ratio_pct;

    if !over_bytes && !over_orphan_ratio && !stats.has_legacy_fts_docs {
        result.message = "Healthy; no FTS rebuild needed.".into();
        return result;
    }

    let staging_path = db_path.with_file_name(format!(
        "transcript_fts.sqlite.rebuild.{}.tmp",
        std::process::id()
    ));
    let mut guard = StagingGuard::new(staging_path.clone());

    let rebuilt_stats = match transcript_fts::rebuild_into_staging(
        repo_str,
        &staging_path,
        policy.fts_max_age_days,
        now_ms,
    ) {
        Ok(s) => s,
        Err(e) => {
            result.deferred = true;
            result.message = format!("deferred: FTS staging rebuild failed: {e}");
            return result;
        }
    };

    // Verify no search reader or writer holds `transcript_fts.sqlite` before swapping.
    let probe = match Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(c) => c,
        Err(e) => {
            result.deferred = true;
            result.message = format!("deferred: cannot lock transcript_fts for swap: {e}");
            return result;
        }
    };
    let _ = probe.busy_timeout(policy.busy_timeout);
    if let Err(e) = probe.execute_batch("BEGIN EXCLUSIVE; COMMIT;") {
        result.deferred = true;
        result.message = if is_sqlite_busy(&e) {
            "deferred: transcript_fts busy; skipped swap".into()
        } else {
            format!("deferred: transcript_fts exclusive check failed: {e}")
        };
        return result;
    }
    let _ = trim_sqlite_connection(&probe);
    drop(probe);

    if let Err(e) = std::fs::rename(&staging_path, db_path) {
        result.deferred = true;
        result.message = format!("deferred: atomic swap of transcript_fts failed: {e}");
        return result;
    }
    guard.disarm();

    // Remove stale WAL/SHM sidecars left from the previous database file.
    for suffix in ["-wal", "-shm"] {
        let mut p = db_path.as_os_str().to_os_string();
        p.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(p));
    }

    result.rebuilt = true;
    result.bytes_after = sqlite_total_bytes(db_path);
    result.message = format!(
        "Rebuilt transcript_fts.sqlite ({} live doc(s), {} -> {} bytes).",
        rebuilt_stats.total_docs, result.bytes_before, result.bytes_after
    );
    result
}

/// Runs daily stamp-gated SQLite hygiene for one repository.
pub(crate) fn maintain_repo_with_policy(
    repo: &Path,
    policy: &MaintenancePolicy,
    now_secs: u64,
) -> RepoMaintenanceOutcome {
    let mut outcome = RepoMaintenanceOutcome {
        repo_path: repo.to_string_lossy().into_owned(),
        ..RepoMaintenanceOutcome::default()
    };
    let devcouncil = repo.join(".devcouncil");
    let Ok(meta) = std::fs::symlink_metadata(&devcouncil) else {
        return outcome;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return outcome;
    }

    let ledger_path = devcouncil.join("ledger.sqlite");
    let fts_path = devcouncil.join("transcript_fts.sqlite");
    let has_ledger = is_regular_non_symlink(&ledger_path);
    let has_fts = is_regular_non_symlink(&fts_path);
    if !has_ledger && !has_fts {
        return outcome;
    }

    let stamp = stamp_path(&devcouncil);
    if !due(&stamp, now_secs, policy.window) {
        outcome.skipped_not_due = true;
        return outcome;
    }

    // Stamp before mutating (modeled on `workbench/retention.rs`) so a repeated
    // failure does not spin on every tick.
    if let Err(e) = write_stamp(&stamp, now_secs) {
        log::warn!(
            target: "hygiene",
            "could not write SQLite hygiene stamp for {}: {e}",
            repo.display()
        );
        return outcome;
    }

    let now_ms = now_secs.saturating_mul(1000);
    if has_ledger {
        outcome
            .stores
            .push(maintain_ledger(repo, &ledger_path, policy, now_ms));
    }
    if has_fts {
        outcome
            .stores
            .push(maintain_transcript_fts(repo, &fts_path, policy, now_ms));
    }
    outcome
}

/// Runs daily stamp-gated SQLite hygiene across all discovered repositories.
pub(crate) fn maintain_repos(
    repos: &BTreeSet<PathBuf>,
    cancel: &AtomicBool,
) -> Vec<RepoMaintenanceOutcome> {
    let policy = MaintenancePolicy::default();
    let now = now_secs();
    let mut out = Vec::new();
    for repo in repos {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let outcome = maintain_repo_with_policy(repo, &policy, now);
        if !outcome.stores.is_empty() {
            out.push(outcome);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ledger::transcript_fts::{ProvenanceDoc, TranscriptFtsStore};

    fn init_repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let repo = crate::engine::process::canonicalize_plain(dir.path()).unwrap();
        crate::test_support::git_in(&repo, &["init", "-b", "main"]);
        (dir, repo)
    }

    #[test]
    fn daily_stamp_gates_missing_recent_expired_and_future_clocks() {
        let dir = tempfile::tempdir().unwrap();
        let stamp = dir.path().join("ledger.sqlite.hygiene");
        let now = 1_700_100_000u64;
        assert!(due(&stamp, now, WINDOW), "missing stamp is due");

        write_stamp(&stamp, now).unwrap();
        assert!(
            !due(&stamp, now + 3600, WINDOW),
            "within 24h window must not be due"
        );
        assert!(
            due(&stamp, now + WINDOW.as_secs(), WINDOW),
            "at 24h boundary must be due"
        );
        assert!(
            due(&stamp, now.saturating_sub(WINDOW.as_secs() + 1), WINDOW),
            "future-dated stamp past window must recover"
        );
    }

    #[test]
    fn new_ledger_uses_incremental_auto_vacuum_and_inventory_reports_freelist() {
        let (_dir, repo) = init_repo();
        let repo_str = repo.to_string_lossy().into_owned();

        ledger::record(ledger::Draft {
            repo_path: repo_str.clone(),
            action: "file.edit".into(),
            object: Some("src/main.rs".into()),
            outcome: Some(ledger::Outcome::Ok),
            ..Default::default()
        });

        let db = repo.join(".devcouncil/ledger.sqlite");
        let conn = Connection::open(&db).unwrap();
        let auto_vacuum: i64 = conn
            .pragma_query_value(None, "auto_vacuum", |r| r.get(0))
            .unwrap();
        assert_eq!(
            auto_vacuum, 2,
            "new ledger.sqlite must use INCREMENTAL auto_vacuum"
        );

        // Bloat and delete rows to create freelist pages.
        let payload = "x".repeat(4000);
        for i in 0..200 {
            conn.execute(
                "INSERT INTO pulse_snapshots (day, repo_path, total_commits, total_loc, bus_factor, coverage_pct, snapshot_json)
                 VALUES (?1, ?2, 1, 10, 1, 50.0, ?3)",
                rusqlite::params![format!("2020-01-{:02}", (i % 28) + 1), format!("{repo_str}#{i}"), payload],
            )
            .unwrap();
        }
        conn.execute("DELETE FROM pulse_snapshots", []).unwrap();
        let _ = trim_sqlite_connection(&conn);
        drop(conn);

        let inv = inventory_repo(&repo);
        assert_eq!(inv.len(), 1);
        assert_eq!(inv[0].store, "ledger");
        assert!(inv[0].bytes > 0);
        assert!(
            inv[0].freelist_pages > 0,
            "expected freelist pages: {:?}",
            inv[0]
        );
        assert!(
            inv[0].reclaimable_bytes > 0,
            "expected reclaimable_bytes > 0: {:?}",
            inv[0]
        );
        assert!(inv[0].error.is_none());
    }

    #[test]
    fn companion_retention_prunes_old_and_removed_worktrees_but_preserves_active_and_intent() {
        let (_dir, repo) = init_repo();
        let repo_str = repo.to_string_lossy().into_owned();
        ledger::record(ledger::Draft {
            repo_path: repo_str.clone(),
            action: "file.edit".into(),
            outcome: Some(ledger::Outcome::Ok),
            ..Default::default()
        });

        let db = repo.join(".devcouncil/ledger.sqlite");
        let conn = Connection::open(&db).unwrap();
        let active_key = ledger::transcript_key(&repo);
        let removed_key = "removed-worktree-key-deadbeef".to_string();

        conn.execute_batch(&format!(
            "INSERT INTO pulse_snapshots (day, repo_path, total_commits, total_loc, bus_factor, snapshot_json)
               VALUES ('2020-01-01', 'r', 1, 1, 1, '{{}}'), ('2026-12-01', 'r', 1, 1, 1, '{{}}');
             INSERT INTO fleet_history (repo_path, day, loc)
               VALUES ('r', '2020-01-01', 10), ('r', '2026-12-01', 20);
             INSERT INTO land_identities (repo_path, target_ref, source_oid, landed_oid, status, recorded_at)
               VALUES ('r', 'refs/heads/main', 'a', 'b', 'confirmed', '2020-01-01T00:00:00.000Z'),
                      ('r', 'refs/heads/main', 'c', 'd', 'intent', '2020-01-01T00:00:00.000Z'),
                      ('r', 'refs/heads/main', 'e', 'f', 'confirmed', '2026-12-01T00:00:00.000Z');
             INSERT INTO transcript_cursors (worktree_key, file_key, byte_offset)
               VALUES ('{active_key}', 'f1', 10), ('{removed_key}', 'f2', 20);
             INSERT INTO reflog_watermarks (worktree_key, ref_name, last_entry_unix)
               VALUES ('{active_key}', 'HEAD', 1), ('{removed_key}', 'HEAD', 2);
             INSERT INTO catch_up_state (worktree_key, completed_at)
               VALUES ('{active_key}', '2026-12-01T00:00:00.000Z'), ('{removed_key}', '2020-01-01T00:00:00.000Z');
             INSERT INTO transcript_baselines (worktree_key, since_utc)
               VALUES ('{active_key}', '2026-01-01T00:00:00.000Z'), ('{removed_key}', '2020-01-01T00:00:00.000Z');"
        ))
        .unwrap();

        let mut active = HashSet::new();
        active.insert(active_key.clone());
        let now_ms = 1_796_860_800_000u64; // ~2026-12-10
        let report =
            ledger::prune_companion_tables_on_conn(&conn, Some(&active), now_ms, 365, 5_000)
                .unwrap();

        assert_eq!(report.pulse_snapshots, 1);
        assert_eq!(report.fleet_history, 1);
        assert_eq!(report.land_identities, 1);
        assert_eq!(report.transcript_cursors, 1);
        assert_eq!(report.reflog_watermarks, 1);
        assert_eq!(report.catch_up_state, 1);
        assert_eq!(report.transcript_baselines, 1);

        // Verify `intent` row and recent `confirmed` row both survived.
        let land_remaining: i64 = conn
            .query_row("SELECT COUNT(*) FROM land_identities", [], |r| r.get(0))
            .unwrap();
        assert_eq!(land_remaining, 2);
        let intent_remaining: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM land_identities WHERE status = 'intent'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(intent_remaining, 1);

        // Verify active worktree rows survived in every worktree-keyed table.
        for table in [
            "transcript_cursors",
            "reflog_watermarks",
            "catch_up_state",
            "transcript_baselines",
        ] {
            let count: i64 = conn
                .query_row(
                    &format!("SELECT COUNT(*) FROM {table} WHERE worktree_key = ?1"),
                    [&active_key],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(count, 1, "active worktree row missing from {table}");
        }
    }

    #[test]
    fn ledger_compaction_reclaims_freelist_and_preserves_inode() {
        let (_dir, repo) = init_repo();
        let repo_str = repo.to_string_lossy().into_owned();
        ledger::record(ledger::Draft {
            repo_path: repo_str.clone(),
            action: "file.edit".into(),
            outcome: Some(ledger::Outcome::Ok),
            ..Default::default()
        });

        let db = repo.join(".devcouncil/ledger.sqlite");
        #[cfg(unix)]
        let ino_before = {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(&db).unwrap().ino()
        };

        // Insert >1,200 pages worth of data, then delete it so freelist > 1,024 pages & > 30%.
        let conn = Connection::open(&db).unwrap();
        let big = "a".repeat(3800);
        conn.execute_batch("BEGIN;").unwrap();
        for i in 0..1300 {
            conn.execute(
                "INSERT INTO pulse_snapshots (day, repo_path, total_commits, total_loc, bus_factor, snapshot_json)
                 VALUES (?1, ?2, 1, 1, 1, ?3)",
                rusqlite::params![format!("2020-01-{:02}", (i % 28) + 1), format!("repo#{i}"), big],
            )
            .unwrap();
        }
        conn.execute_batch("COMMIT;").unwrap();
        let _ = trim_sqlite_connection(&conn);
        drop(conn);

        let now = 1_796_860_800u64;
        let outcome = maintain_repo_with_policy(&repo, &MaintenancePolicy::default(), now);
        assert!(!outcome.skipped_not_due);
        assert_eq!(outcome.stores.len(), 1);
        let res = &outcome.stores[0];
        assert!(res.compacted, "expected ledger compaction: {res:?}");
        assert!(
            res.bytes_after < res.bytes_before,
            "expected smaller ledger after compaction: before={} after={}",
            res.bytes_before,
            res.bytes_after
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let ino_after = std::fs::metadata(&db).unwrap().ino();
            assert_eq!(
                ino_before, ino_after,
                "ledger.sqlite inode must never change"
            );
        }

        // Second run within 24h must be gated by the daily stamp.
        let second = maintain_repo_with_policy(&repo, &MaintenancePolicy::default(), now + 60);
        assert!(second.skipped_not_due);
    }

    #[test]
    fn busy_ledger_defers_compaction_cleanly_without_corruption() {
        let (_dir, repo) = init_repo();
        let repo_str = repo.to_string_lossy().into_owned();
        ledger::record(ledger::Draft {
            repo_path: repo_str.clone(),
            action: "file.edit".into(),
            outcome: Some(ledger::Outcome::Ok),
            ..Default::default()
        });

        let db = repo.join(".devcouncil/ledger.sqlite");
        let holder = Connection::open(&db).unwrap();
        holder.execute_batch("BEGIN EXCLUSIVE;").unwrap();

        let policy = MaintenancePolicy {
            busy_timeout: Duration::from_millis(20),
            ..MaintenancePolicy::default()
        };
        let outcome = maintain_repo_with_policy(&repo, &policy, 1_796_860_800);
        assert_eq!(outcome.stores.len(), 1);
        assert!(
            outcome.stores[0].deferred,
            "expected deferred outcome: {:?}",
            outcome.stores[0]
        );

        holder.execute_batch("ROLLBACK;").unwrap();
        drop(holder);

        // Concurrent/subsequent write still succeeds cleanly.
        ledger::record(ledger::Draft {
            repo_path: repo_str,
            action: "file.edit".into(),
            object: Some("src/after.rs".into()),
            outcome: Some(ledger::Outcome::Ok),
            ..Default::default()
        });
    }

    #[test]
    fn fts_rebuild_drops_expired_entries_and_stays_under_ceiling() {
        let (_dir, repo) = init_repo();
        let repo_str = repo.to_string_lossy().into_owned();

        // Record one live ledger event.
        ledger::record(ledger::Draft {
            repo_path: repo_str.clone(),
            action: "file.edit".into(),
            object: Some("src/live_feature.rs".into()),
            outcome: Some(ledger::Outcome::Ok),
            detail_json: Some("{\"note\":\"keep_me_token\"}".into()),
            ..Default::default()
        });

        // Create an oversized transcript_fts.sqlite with expired orphan turn:* and ledger:* docs.
        let fts_path = repo.join(".devcouncil/transcript_fts.sqlite");
        let mut store = TranscriptFtsStore::open(&fts_path).unwrap();
        let mut stale_docs = Vec::new();
        for i in 0..80 {
            stale_docs.push(ProvenanceDoc {
                doc_id: format!("turn:expired-{i}"),
                source_kind: "turn_checkpoint".into(),
                session_id: "old-sess".into(),
                file_path: Some(format!("src/old_{i}.rs")),
                timestamp: "2020-01-01T00:00:00.000Z".into(),
                body: format!("expired_orphan_token_{i} {}", "padding ".repeat(80)),
            });
        }
        store.index_docs(&stale_docs).unwrap();
        drop(store);

        let before_bytes = sqlite_total_bytes(&fts_path);
        let policy = MaintenancePolicy {
            fts_max_bytes: before_bytes / 2,
            fts_max_age_days: 365,
            ..MaintenancePolicy::default()
        };
        let now = now_secs();
        let outcome = maintain_repo_with_policy(&repo, &policy, now);
        let fts_res = outcome
            .stores
            .iter()
            .find(|s| s.store == "transcript_fts")
            .expect("fts maintenance result");
        assert!(fts_res.rebuilt, "expected FTS rebuild: {fts_res:?}");
        assert!(
            fts_res.bytes_after < fts_res.bytes_before,
            "expected smaller FTS DB after rebuild: before={} after={}",
            fts_res.bytes_before,
            fts_res.bytes_after
        );

        // Verify live event is searchable and expired orphan entries are gone.
        let rebuilt = TranscriptFtsStore::open(&fts_path).unwrap();
        let live_hits = rebuilt.search("keep_me_token", 10).unwrap();
        assert_eq!(live_hits.len(), 1);
        let stale_hits = rebuilt.search("expired_orphan_token_0", 10).unwrap();
        assert!(stale_hits.is_empty(), "expired orphan should be dropped");

        // Verify fts_docs table does not exist.
        let stats =
            transcript_fts::inspect_fts_stats(&fts_path, None, Duration::from_millis(50)).unwrap();
        assert!(!stats.has_legacy_fts_docs);
    }
}
