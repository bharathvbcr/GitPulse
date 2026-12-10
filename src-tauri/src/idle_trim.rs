//! Idle memory trimming pass run when the main WebView hibernates.
//!
//! Releases cold in-process caches (`engine::ref_cache`, `docs::vault_cache`,
//! `analyzer::coverage`, `syntax`, `engine::worktree`),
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

/// Best-effort bounded idle trim on an already-open SQLite connection.
///
/// Releases page-cache memory (`PRAGMA shrink_memory`) and attempts a bounded
/// `PRAGMA wal_checkpoint(TRUNCATE)` so `-wal` files cannot grow without bound.
/// If active readers hold a WAL snapshot past [`WAL_CHECKPOINT_BUSY_TIMEOUT`],
/// falls back cleanly to `PRAGMA wal_checkpoint(PASSIVE)` and always restores
/// the connection's prior `busy_timeout`.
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

/// Summary of work performed during an idle memory trim pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct IdleTrimReport {
    pub ref_cache_evicted: usize,
    pub docs_vault_evicted: usize,
    pub coverage_cache_evicted: usize,
    pub syntax_set_dropped: bool,
    pub worktree_cache_evicted: usize,
    pub sqlite_trimmed: usize,
    pub watchers_retired: usize,
    pub os_allocator_trimmed: bool,
}

/// Runs a best-effort, non-blocking idle memory trim pass across caches,
/// already-open idle SQLite connections, pre-hibernation file watchers, and
/// the OS heap allocator.
#[cfg(feature = "gui")]
pub fn run_idle_trim<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> IdleTrimReport {
    run_idle_trim_for_epoch(app, crate::watcher::lifecycle::current_epoch())
}

/// Like [`run_idle_trim`], retiring only watch sessions whose lifecycle epoch
/// is at or before `max_watcher_epoch` so a rapid wake never loses post-wake
/// watches.
#[cfg(feature = "gui")]
pub fn run_idle_trim_for_epoch<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    max_watcher_epoch: u64,
) -> IdleTrimReport {
    let watchers_retired =
        crate::watcher::lifecycle::retire_hibernated_watchers(max_watcher_epoch).retired;
    let ref_cache_evicted = crate::engine::ref_cache::trim_idle();
    let _gix_pool_evicted = crate::engine::gix_pool::trim_idle();
    let docs_vault_evicted = crate::docs::trim_idle_cache();
    let coverage_cache_evicted = crate::analyzer::coverage::trim_idle();
    let syntax_set_dropped = crate::syntax::trim_idle();
    let worktree_cache_evicted = crate::engine::worktree::trim_idle();
    let sqlite_trimmed = trim_idle_sqlite_stores(app);
    let os_allocator_trimmed = trim_os_allocator();
    IdleTrimReport {
        ref_cache_evicted,
        docs_vault_evicted,
        coverage_cache_evicted,
        syntax_set_dropped,
        worktree_cache_evicted,
        sqlite_trimmed,
        watchers_retired,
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
            coverage_cache_evicted: 4,
            syntax_set_dropped: true,
            worktree_cache_evicted: 5,
            sqlite_trimmed: 1,
            watchers_retired: 4,
            os_allocator_trimmed: true,
        };
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["ref_cache_evicted"], 3);
        assert_eq!(json["docs_vault_evicted"], 2);
        assert_eq!(json["coverage_cache_evicted"], 4);
        assert_eq!(json["syntax_set_dropped"], true);
        assert_eq!(json["worktree_cache_evicted"], 5);
        assert_eq!(json["sqlite_trimmed"], 1);
        assert_eq!(json["watchers_retired"], 4);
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
}
