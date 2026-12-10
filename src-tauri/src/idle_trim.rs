//! Idle memory trimming pass run when the main WebView hibernates.
//!
//! Releases cold in-process caches (`engine::ref_cache`, `docs::vault_cache`),
//! performs bounded `PRAGMA shrink_memory; PRAGMA wal_checkpoint(TRUNCATE);`
//! (falling back to `PASSIVE` when active readers block)
//! on existing idle SQLite connections (`workbench`, `churn_store`, `ledger`)
//! without opening any new connections, and asks the OS allocator to release
//! unused heap pages back to the system.

use serde::Serialize;
#[cfg(feature = "gui")]
use tauri::Manager as _;

/// Maximum time a `PRAGMA wal_checkpoint(TRUNCATE)` pass waits on active
/// readers before falling back to a non-blocking `PASSIVE` checkpoint.
const WAL_CHECKPOINT_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(50);

/// Maximum time a one-time legacy `auto_vacuum = NONE` -> `INCREMENTAL`
/// `VACUUM` migration waits on concurrent writers before deferring to a later
/// background pass.
const LEGACY_VACUUM_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(200);

/// Default maximum freelist pages reclaimed in one bounded
/// `PRAGMA incremental_vacuum(N)` pass (~2 MiB at SQLite's 4 KiB page size).
pub(crate) const IDLE_INCREMENTAL_VACUUM_PAGES: i64 = 512;

/// Minimum dead freelist pages before a legacy `auto_vacuum = NONE` database
/// triggers a one-time `PRAGMA auto_vacuum = INCREMENTAL; VACUUM;` migration
/// (~4 MiB at SQLite's default 4 KiB page size, matching `workbench/retention.rs`).
pub(crate) const VACUUM_MIN_FREE_PAGES: i64 = 1_024;

/// Minimum freelist ratio (`free_pages / page_count`, in percent) before a
/// legacy `auto_vacuum = NONE` database triggers a one-time `VACUUM` migration
/// (matching `workbench/retention.rs`).
pub(crate) const VACUUM_MIN_FREE_RATIO_PCT: i64 = 30;

/// Best-effort bounded idle trim on an already-open SQLite connection.
///
/// Releases page-cache memory (`PRAGMA shrink_memory`) and attempts a bounded
/// `PRAGMA wal_checkpoint(TRUNCATE)` so `-wal` files cannot grow without bound.
/// If active readers hold a WAL snapshot past [`WAL_CHECKPOINT_BUSY_TIMEOUT`],
/// falls back cleanly to `PRAGMA wal_checkpoint(PASSIVE)` and always restores
/// the connection's prior `busy_timeout`.
///
/// Deliberately does NOT run `incremental_vacuum` or `VACUUM`, so interactive
/// callers (such as `TranscriptFtsStore::checkpoint_wal_truncated`) never pay
/// compaction overhead.
pub(crate) fn trim_sqlite_connection(conn: &rusqlite::Connection) -> bool {
    let shrink_ok = conn.execute_batch("PRAGMA shrink_memory;").is_ok();
    let prev_timeout_ms: i64 = conn
        .pragma_query_value(None, "busy_timeout", |row| row.get(0))
        .unwrap_or(0);
    let _ = conn.busy_timeout(WAL_CHECKPOINT_BUSY_TIMEOUT);

    let checkpoint_ok = match conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| {
        row.get::<_, i64>(0)
    }) {
        Ok(0) => true,
        Ok(_) | Err(_) => conn
            .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |row| {
                row.get::<_, i64>(0)
            })
            .is_ok(),
    };

    let restore_ms = u64::try_from(prev_timeout_ms).unwrap_or(0);
    let _ = conn.busy_timeout(std::time::Duration::from_millis(restore_ms));
    shrink_ok && checkpoint_ok
}

/// Best-effort bounded idle trim with capped `PRAGMA incremental_vacuum(N)`.
///
/// When `PRAGMA auto_vacuum` is `2` (`INCREMENTAL`) and `PRAGMA freelist_count`
/// is positive, reclaims at most `max_pages` freelist pages before running
/// `PRAGMA shrink_memory` and `PRAGMA wal_checkpoint(TRUNCATE)` (with `PASSIVE`
/// fallback). Always restores the connection's prior `busy_timeout`.
pub(crate) fn trim_sqlite_connection_with_vacuum(
    conn: &rusqlite::Connection,
    max_pages: i64,
) -> bool {
    if max_pages > 0 {
        let prev_timeout_ms: i64 = conn
            .pragma_query_value(None, "busy_timeout", |row| row.get(0))
            .unwrap_or(0);
        let _ = conn.busy_timeout(WAL_CHECKPOINT_BUSY_TIMEOUT);

        let auto_vacuum: i64 = conn
            .pragma_query_value(None, "auto_vacuum", |row| row.get(0))
            .unwrap_or(0);
        if auto_vacuum == 2 {
            let free_pages: i64 = conn
                .pragma_query_value(None, "freelist_count", |row| row.get(0))
                .unwrap_or(0);
            if free_pages > 0 {
                let _ = conn.execute_batch(&format!("PRAGMA incremental_vacuum({max_pages});"));
            }
        }

        let restore_ms = u64::try_from(prev_timeout_ms).unwrap_or(0);
        let _ = conn.busy_timeout(std::time::Duration::from_millis(restore_ms));
    }
    trim_sqlite_connection(conn)
}

/// Inspects `(page_count, freelist_count, auto_vacuum)` on `conn` and reports
/// whether a legacy `auto_vacuum = NONE` database has crossed the freelist
/// bloat threshold (`>= 1,024` free pages and `>= 30%` of `page_count`).
pub(crate) fn legacy_freelist_needs_vacuum(
    conn: &rusqlite::Connection,
) -> Result<(bool, i64, i64, i64), rusqlite::Error> {
    let page_count: i64 = conn.pragma_query_value(None, "page_count", |r| r.get(0))?;
    let free_pages: i64 = conn.pragma_query_value(None, "freelist_count", |r| r.get(0))?;
    let auto_vacuum: i64 = conn.pragma_query_value(None, "auto_vacuum", |r| r.get(0))?;
    let needs = auto_vacuum == 0
        && page_count > 0
        && free_pages >= VACUUM_MIN_FREE_PAGES
        && free_pages.saturating_mul(100) / page_count >= VACUUM_MIN_FREE_RATIO_PCT;
    Ok((needs, page_count, free_pages, auto_vacuum))
}

/// One-time background migration for legacy `auto_vacuum = NONE` databases
/// whose freelist bloat exceeds [`VACUUM_MIN_FREE_PAGES`] and
/// [`VACUUM_MIN_FREE_RATIO_PCT`].
///
/// Compacts in place via `PRAGMA auto_vacuum = INCREMENTAL; VACUUM;` under a
/// bounded `busy_timeout`, preserving open file handles and inode identity.
/// Must only be called off interactive IPC paths. Returns `true` if migration
/// ran and succeeded.
pub(crate) fn migrate_legacy_auto_vacuum_if_bloated(conn: &rusqlite::Connection) -> bool {
    let Ok((true, page_count, free_pages, _)) = legacy_freelist_needs_vacuum(conn) else {
        return false;
    };
    let prev_timeout_ms: i64 = conn
        .pragma_query_value(None, "busy_timeout", |row| row.get(0))
        .unwrap_or(0);
    let _ = conn.busy_timeout(LEGACY_VACUUM_BUSY_TIMEOUT);

    let migrated = conn
        .execute_batch("PRAGMA auto_vacuum = INCREMENTAL; VACUUM;")
        .map_err(|err| {
            log::warn!(
                target: "idle_trim",
                "legacy auto_vacuum migration deferred (pages={page_count}, free={free_pages}): {err}"
            );
        })
        .is_ok();

    let restore_ms = u64::try_from(prev_timeout_ms).unwrap_or(0);
    let _ = conn.busy_timeout(std::time::Duration::from_millis(restore_ms));

    if migrated {
        let _ = trim_sqlite_connection(conn);
    }
    migrated
}

/// Summary of work performed during an idle memory trim pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct IdleTrimReport {
    pub ref_cache_evicted: usize,
    pub docs_vault_evicted: usize,
    pub sqlite_trimmed: usize,
    pub os_allocator_trimmed: bool,
}

/// Runs a best-effort, non-blocking idle memory trim pass across caches,
/// already-open idle SQLite connections, and the OS heap allocator.
#[cfg(feature = "gui")]
pub fn run_idle_trim<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> IdleTrimReport {
    let ref_cache_evicted = crate::engine::ref_cache::trim_idle();
    let docs_vault_evicted = crate::docs::trim_idle_cache();
    let sqlite_trimmed = trim_idle_sqlite_stores(app);
    let os_allocator_trimmed = trim_os_allocator();
    IdleTrimReport {
        ref_cache_evicted,
        docs_vault_evicted,
        sqlite_trimmed,
        os_allocator_trimmed,
    }
}

#[cfg(feature = "gui")]
fn trim_idle_sqlite_stores<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> usize {
    let mut trimmed = 0usize;

    if let Some(workbench) = app.try_state::<crate::workbench::WorkbenchState>() {
        if workbench.trim_idle() {
            trimmed += 1;
        }
    }

    trimmed += crate::engine::churn_store::trim_idle();
    trimmed += crate::ledger::trim_idle();
    trimmed
}

/// Asks the platform memory allocator to release idle heap pages back to the OS.
pub fn trim_os_allocator() -> bool {
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
        // SAFETY: Passing `NULL` for `zone` and `0` for `goal` is documented by
        // Apple's `<malloc/malloc.h>` to relieve pressure across all zones
        // safely without touching live allocations.
        unsafe {
            let _ = malloc_zone_pressure_relief(std::ptr::null_mut(), 0);
        }
        true
    }
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        extern "C" {
            fn malloc_trim(pad: libc::size_t) -> std::os::raw::c_int;
        }
        // SAFETY: `malloc_trim(0)` is thread-safe in glibc and releases free
        // top-of-heap pages back to the kernel.
        unsafe {
            let _ = malloc_trim(0);
        }
        true
    }
    #[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
    {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn idle_trim_report_serializes_expected_fields() {
        let report = IdleTrimReport {
            ref_cache_evicted: 3,
            docs_vault_evicted: 2,
            sqlite_trimmed: 1,
            os_allocator_trimmed: true,
        };
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["ref_cache_evicted"], 3);
        assert_eq!(json["docs_vault_evicted"], 2);
        assert_eq!(json["sqlite_trimmed"], 1);
        assert_eq!(json["os_allocator_trimmed"], true);
    }

    #[test]
    fn allocator_trim_is_safe_under_live_allocations() {
        let mut live = vec![vec![42u8; 4096]; 64];
        let trimmed = trim_os_allocator();
        #[cfg(any(target_os = "macos", all(target_os = "linux", target_env = "gnu")))]
        assert!(trimmed);
        #[cfg(not(any(target_os = "macos", all(target_os = "linux", target_env = "gnu"))))]
        let _ = trimmed;

        assert_eq!(live.len(), 64);
        assert_eq!(live[0][0], 42);
        live.clear();
        let _ = trim_os_allocator();
    }

    #[test]
    fn workbench_trim_idle_is_nonblocking_when_unopened() {
        let wb = crate::workbench::WorkbenchState::default();
        assert!(!wb.trim_idle());
    }

    #[test]
    fn trim_sqlite_connection_truncates_wal_and_falls_back_when_reader_blocks() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("wal-test.sqlite");
        let wal_path = dir.path().join("wal-test.sqlite-wal");

        let writer = rusqlite::Connection::open(&db_path).unwrap();
        writer
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA wal_autocheckpoint = 0;
                 PRAGMA busy_timeout = 250;
                 CREATE TABLE items (id INTEGER PRIMARY KEY, payload TEXT);",
            )
            .unwrap();
        for i in 0..200 {
            writer
                .execute(
                    "INSERT INTO items (payload) VALUES (?1)",
                    [format!("row-{i}-{}", "x".repeat(256))],
                )
                .unwrap();
        }
        assert!(
            wal_path.metadata().map(|m| m.len()).unwrap_or(0) > 0,
            "WAL should have uncheckpointed frames before trim"
        );

        // Hold an active read snapshot on a second connection so TRUNCATE sees
        // a busy reader and must fall back cleanly to PASSIVE.
        let reader = rusqlite::Connection::open(&db_path).unwrap();
        reader
            .execute_batch("BEGIN; SELECT count(*) FROM items;")
            .unwrap();
        assert!(trim_sqlite_connection(&writer));
        let restored: i64 = writer
            .pragma_query_value(None, "busy_timeout", |row| row.get(0))
            .unwrap();
        assert_eq!(restored, 250, "busy_timeout must be restored");

        // Release the active reader; the next trim truncates the WAL to 0 bytes.
        reader.execute_batch("COMMIT;").unwrap();
        drop(reader);
        assert!(trim_sqlite_connection(&writer));
        let wal_len_after = wal_path.metadata().map(|m| m.len()).unwrap_or(0);
        assert_eq!(wal_len_after, 0, "WAL should be truncated to 0 bytes");
    }

    #[test]
    fn trim_sqlite_connection_with_vacuum_reclaims_freelist_and_shrinks_file() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("inc-vac.sqlite");

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA auto_vacuum = INCREMENTAL;
             PRAGMA journal_mode = WAL;
             PRAGMA busy_timeout = 300;
             CREATE TABLE blobs (id INTEGER PRIMARY KEY, data TEXT);",
        )
        .unwrap();
        let payload = "a".repeat(4096);
        for _ in 0..200 {
            conn.execute("INSERT INTO blobs (data) VALUES (?1)", [&payload])
                .unwrap();
        }
        assert!(trim_sqlite_connection(&conn));
        let size_full = db_path.metadata().unwrap().len();

        // Delete most rows and checkpoint without vacuuming so freelist grows.
        conn.execute("DELETE FROM blobs WHERE id > 10", []).unwrap();
        assert!(trim_sqlite_connection(&conn));
        let free_before: i64 = conn
            .pragma_query_value(None, "freelist_count", |r| r.get(0))
            .unwrap();
        assert!(
            free_before > 50,
            "expected positive freelist after delete, got {free_before}"
        );

        assert!(trim_sqlite_connection_with_vacuum(
            &conn,
            IDLE_INCREMENTAL_VACUUM_PAGES
        ));
        let free_after: i64 = conn
            .pragma_query_value(None, "freelist_count", |r| r.get(0))
            .unwrap();
        let size_after = db_path.metadata().unwrap().len();
        let restored: i64 = conn
            .pragma_query_value(None, "busy_timeout", |r| r.get(0))
            .unwrap();

        assert_eq!(restored, 300, "busy_timeout must be restored");
        assert!(
            free_after < free_before,
            "freelist_count should decrease: before={free_before}, after={free_after}"
        );
        assert!(
            size_after < size_full,
            "database file should shrink on disk: before={size_full}, after={size_after}"
        );
    }

    #[test]
    fn migrate_legacy_auto_vacuum_converts_bloated_db_in_place_and_skips_small_freelist() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("legacy-vac.sqlite");

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        conn.execute_batch(
            "PRAGMA auto_vacuum = NONE;
             PRAGMA journal_mode = WAL;
             PRAGMA busy_timeout = 350;
             CREATE TABLE blobs (id INTEGER PRIMARY KEY, data TEXT);",
        )
        .unwrap();

        // Small freelist below 1,024 pages must NOT trigger legacy VACUUM.
        let payload = "b".repeat(4096);
        for _ in 0..40 {
            conn.execute("INSERT INTO blobs (data) VALUES (?1)", [&payload])
                .unwrap();
        }
        conn.execute("DELETE FROM blobs", []).unwrap();
        assert!(!migrate_legacy_auto_vacuum_if_bloated(&conn));
        let mode_small: i64 = conn
            .pragma_query_value(None, "auto_vacuum", |r| r.get(0))
            .unwrap();
        assert_eq!(mode_small, 0, "below-threshold DB must stay auto_vacuum=0");

        // Now exceed 1,024 free pages and 30% of page_count (~5 MiB).
        conn.execute_batch("BEGIN;").unwrap();
        for _ in 0..1_400 {
            conn.execute("INSERT INTO blobs (data) VALUES (?1)", [&payload])
                .unwrap();
        }
        conn.execute_batch("COMMIT;").unwrap();
        conn.execute("DELETE FROM blobs WHERE id > 50", []).unwrap();
        assert!(trim_sqlite_connection(&conn));

        let (needs, page_count, free_pages, auto_vacuum) =
            legacy_freelist_needs_vacuum(&conn).unwrap();
        assert!(
            needs,
            "expected legacy vacuum needed (pages={page_count}, free={free_pages}, mode={auto_vacuum})"
        );
        let size_before = db_path.metadata().unwrap().len();
        #[cfg(unix)]
        let ino_before = {
            use std::os::unix::fs::MetadataExt;
            db_path.metadata().unwrap().ino()
        };

        assert!(migrate_legacy_auto_vacuum_if_bloated(&conn));

        let mode_after: i64 = conn
            .pragma_query_value(None, "auto_vacuum", |r| r.get(0))
            .unwrap();
        let free_after: i64 = conn
            .pragma_query_value(None, "freelist_count", |r| r.get(0))
            .unwrap();
        let size_after = db_path.metadata().unwrap().len();
        let restored: i64 = conn
            .pragma_query_value(None, "busy_timeout", |r| r.get(0))
            .unwrap();

        assert_eq!(mode_after, 2, "legacy DB must convert to INCREMENTAL (2)");
        assert_eq!(free_after, 0, "freelist should be empty after VACUUM");
        assert_eq!(restored, 350, "busy_timeout must be restored");
        assert!(
            size_after < size_before,
            "file should shrink after legacy VACUUM: before={size_before}, after={size_after}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                db_path.metadata().unwrap().ino(),
                ino_before,
                "VACUUM must preserve inode identity in place"
            );
        }
    }
}
