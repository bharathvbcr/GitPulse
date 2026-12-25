// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Idle memory trimming pass run when the main WebView hibernates.
//!
//! Releases cold in-process caches (`engine::ref_cache`, `docs::vault_cache`),
//! performs bounded `PRAGMA shrink_memory; PRAGMA wal_checkpoint(TRUNCATE);`
//! (falling back to `PASSIVE` when active readers block)
//! on existing idle SQLite connections (`workbench`, `churn_store`, `ledger`)
//! without opening any new connections, and asks the OS allocator to release
//! unused heap pages back to the system.

use serde::Serialize;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;
#[cfg(feature = "gui")]
use tauri::Manager as _;

/// Supervisor subsystem name for the periodic idle resource reaper.
pub const RUNTIME_RESOURCE_REAPER_SUBSYSTEM: &str = "runtime-resource-reaper";

/// Interval between periodic idle resource reap passes.
pub const RUNTIME_RESOURCE_REAPER_INTERVAL: Duration = Duration::from_secs(60);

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
    pub sqlite_trimmed: usize,
    pub mcp_clients_evicted: usize,
    pub os_allocator_trimmed: bool,
}

/// Runs the non-Tauri portion of the idle memory trim pass: evicts cold
/// in-process caches (`engine::ref_cache`, `docs::vault_cache`, the palette's file indexes), evicts idle
/// pooled `devmap mcp` clients, trims already-open idle SQLite stores
/// (`churn_store`, `ledger`, plus an optional `WorkbenchState`), and asks the
/// OS allocator to release unused heap pages.
pub fn run_idle_trim_core(workbench: Option<&crate::workbench::WorkbenchState>) -> IdleTrimReport {
    let ref_cache_evicted = crate::engine::ref_cache::trim_idle();
    let _ = crate::engine::gix_pool::trim_idle();
    let _ = crate::engine::worktree::diff_stamp_trim_idle();
    let docs_vault_evicted = crate::docs::trim_idle_cache();
    // A hidden app has no palette open; the next one lists again.
    crate::palette::release();
    let mut sqlite_trimmed = 0usize;
    if let Some(wb) = workbench {
        if wb.trim_idle() {
            sqlite_trimmed += 1;
        }
    }
    sqlite_trimmed += crate::engine::churn_store::trim_idle();
    sqlite_trimmed += crate::ledger::trim_idle();
    sqlite_trimmed += crate::ledger::transcript_fts::trim_idle();
    sqlite_trimmed += crate::sysload::sampler::trim_idle_workbench_runs_cache();
    let _ = crate::sysload::sampler::trim_idle_agent_terminals_cache();
    let mcp_clients_evicted = crate::devmap::serve::evict_idle_mcp_clients();
    let os_allocator_trimmed = trim_os_allocator();
    IdleTrimReport {
        ref_cache_evicted,
        docs_vault_evicted,
        sqlite_trimmed,
        mcp_clients_evicted,
        os_allocator_trimmed,
    }
}

/// Supervised background service that periodically reaps idle `devmap mcp`
/// client processes without performing disk scans or network I/O.
///
/// Sleeps on a stop-aware condvar wait handle so [`Self::stop`] (and [`Drop`])
/// wakes and joins the worker promptly during app shutdown.
pub struct RuntimeResourceReaper {
    stop: Arc<(Mutex<bool>, Condvar)>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl RuntimeResourceReaper {
    /// Signals the reaper thread to exit and waits for it to join.
    /// Idempotent across repeated calls.
    pub fn stop(&self) {
        let (lock, cvar) = &*self.stop;
        {
            let mut stopped = lock.lock().unwrap_or_else(PoisonError::into_inner);
            *stopped = true;
            cvar.notify_all();
        }
        if let Some(handle) = self
            .thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        {
            let _ = handle.join();
        }
    }
}

impl Drop for RuntimeResourceReaper {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Starts the supervised `runtime-resource-reaper` background service on a 60 s
/// cadence, evicting idle pooled `devmap mcp` clients past `MCP_POOL_IDLE_TTL`.
pub fn start_runtime_resource_reaper() -> std::io::Result<RuntimeResourceReaper> {
    start_runtime_resource_reaper_with(
        RUNTIME_RESOURCE_REAPER_INTERVAL,
        crate::devmap::serve::evict_idle_mcp_clients,
    )
}

/// Starts a supervised `runtime-resource-reaper` thread with a custom interval
/// and reap callback. Exposed for deterministic unit tests.
pub(crate) fn start_runtime_resource_reaper_with<F>(
    interval: Duration,
    reap: F,
) -> std::io::Result<RuntimeResourceReaper>
where
    F: Fn() -> usize + Send + Sync + 'static,
{
    let stop = Arc::new((Mutex::new(false), Condvar::new()));
    let worker_stop = Arc::clone(&stop);
    let reap = Arc::new(reap);
    let handle = crate::supervisor::spawn_service(RUNTIME_RESOURCE_REAPER_SUBSYSTEM, move || {
        let (lock, cvar) = &*worker_stop;
        let mut stopped = lock.lock().unwrap_or_else(PoisonError::into_inner);
        while !*stopped {
            let (next_guard, _) = cvar
                .wait_timeout(stopped, interval)
                .unwrap_or_else(PoisonError::into_inner);
            stopped = next_guard;
            if *stopped {
                break;
            }
            drop(stopped);
            let _ = reap();
            crate::supervisor::note_recovered(RUNTIME_RESOURCE_REAPER_SUBSYSTEM);
            stopped = lock.lock().unwrap_or_else(PoisonError::into_inner);
        }
    })?;
    Ok(RuntimeResourceReaper {
        stop,
        thread: Mutex::new(Some(handle)),
    })
}

/// Runs a best-effort, non-blocking idle memory trim pass across caches,
/// already-open idle SQLite connections, and the OS heap allocator.
#[cfg(feature = "gui")]
pub fn run_idle_trim<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> IdleTrimReport {
    let workbench = app.try_state::<crate::workbench::WorkbenchState>();
    run_idle_trim_core(workbench.as_deref())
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

/// Returns the current live resident/physical memory footprint of this process
/// in bytes so hibernation trims can measure actual memory reclamation.
///
/// * **Linux**: reads `/proc/self/statm` resident pages multiplied by
///   `sysconf(_SC_PAGESIZE)`.
/// * **macOS**: queries `libc::proc_pid_rusage` (`RUSAGE_INFO_V4`) for
///   `ri_phys_footprint`, which drops when pages are freed or released via
///   `malloc_zone_pressure_relief` (unlike `getrusage().ru_maxrss`, which is a
///   monotonic high-water mark).
pub fn current_rss_bytes() -> u64 {
    #[cfg(target_os = "linux")]
    {
        if let Ok(statm) = std::fs::read_to_string("/proc/self/statm") {
            let pages: u64 = statm
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            // SAFETY: `sysconf(_SC_PAGESIZE)` is a thread-safe POSIX query.
            let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64;
            return pages.saturating_mul(page_size);
        }
        0
    }
    #[cfg(target_os = "macos")]
    {
        let mut info = std::mem::MaybeUninit::<libc::rusage_info_v4>::zeroed();
        // SAFETY: `info` is an owned `rusage_info_v4` buffer matching
        // `RUSAGE_INFO_V4` for the current process ID.
        let rc = unsafe {
            libc::proc_pid_rusage(
                std::process::id() as i32,
                libc::RUSAGE_INFO_V4,
                info.as_mut_ptr().cast(),
            )
        };
        if rc == 0 {
            // SAFETY: `proc_pid_rusage` succeeded and initialized `info`.
            let info = unsafe { info.assume_init() };
            return info.ri_phys_footprint;
        }
        0
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
    {
        let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
        if rc == 0 {
            return (usage.ru_maxrss as u64).saturating_mul(1024);
        }
        0
    }
    #[cfg(not(unix))]
    {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn current_rss_bytes_decreases_after_dropping_large_buffer() {
        const ALLOC_BYTES: usize = 32 * 1024 * 1024;
        // Mapped, not allocated: what is measured is the reading, and an
        // allocator may keep a freed block. macOS 27's does: a freed 32 MB
        // stays in the footprint, and `malloc_zone_pressure_relief` gives
        // nothing back.
        // SAFETY: a private anonymous mapping of its own, unmapped once below.
        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                ALLOC_BYTES,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            )
        };
        assert_ne!(map, libc::MAP_FAILED);
        // Touch every page so the kernel backs the mapping with resident
        // physical memory before sampling.
        for offset in (0..ALLOC_BYTES).step_by(4096) {
            // SAFETY: `offset` is inside the mapping made above.
            unsafe { map.cast::<u8>().add(offset).write_volatile(0x5a) };
        }
        let rss_peak = current_rss_bytes();
        assert!(rss_peak > 0, "expected non-zero peak RSS");

        // SAFETY: the whole mapping made above, which nothing else refers to.
        assert_eq!(unsafe { libc::munmap(map, ALLOC_BYTES) }, 0);

        let rss_after = current_rss_bytes();
        assert!(rss_after > 0, "expected non-zero post-drop RSS");
        assert!(
            rss_after < rss_peak,
            "expected live RSS to decrease after dropping {ALLOC_BYTES}-byte buffer (peak={rss_peak}, after={rss_after}); monotonic ru_maxrss would never drop"
        );
    }

    #[test]
    fn idle_trim_report_serializes_expected_fields() {
        let report = IdleTrimReport {
            ref_cache_evicted: 3,
            docs_vault_evicted: 2,
            sqlite_trimmed: 1,
            mcp_clients_evicted: 4,
            os_allocator_trimmed: true,
        };
        let json = serde_json::to_value(&report).unwrap();
        assert_eq!(json["ref_cache_evicted"], 3);
        assert_eq!(json["docs_vault_evicted"], 2);
        assert_eq!(json["sqlite_trimmed"], 1);
        assert_eq!(json["mcp_clients_evicted"], 4);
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

    #[cfg(unix)]
    #[test]
    fn runtime_resource_reaper_evicts_idle_mcp_clients_without_acquire() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let serial = crate::test_support::env::env_serial();
        crate::devmap::serve::clear_mcp_client_pool();

        let temp = tempfile::tempdir().expect("tempdir");
        let repo = temp.path().join("repo");
        std::fs::create_dir_all(&repo).expect("mkdir repo");
        let mock_bin = temp.path().join("mock-devmap");
        let script = r#"#!/bin/sh
while IFS= read -r line; do
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25"}}\n'
      ;;
    *'"method":"notifications/initialized"'*)
      ;;
    *'"method":"tools/call"'*)
      id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"structuredContent":{"ok":true}}}\n' "$id"
      ;;
  esac
done
"#;
        std::fs::write(&mock_bin, script).expect("write mock devmap");
        let mut perms = std::fs::metadata(&mock_bin).expect("meta").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&mock_bin, perms).expect("chmod");
        let mock_str = mock_bin.to_str().expect("utf8").to_string();
        let _bind =
            crate::test_support::env::bind_env(&serial).set("WAYLODE_DEVMAP_BIN", &mock_str);

        let _ = crate::devmap::serve::call_mcp_tool(
            &repo,
            "devmap_status",
            serde_json::json!({}),
            Duration::from_secs(5),
        )
        .expect("spawn pooled devmap mcp client");

        let reaped_total = Arc::new(AtomicUsize::new(0));
        let reaped_counter = Arc::clone(&reaped_total);
        let reaper = start_runtime_resource_reaper_with(Duration::from_millis(25), move || {
            let n = crate::devmap::serve::evict_idle_mcp_clients_with_ttl(Duration::ZERO);
            reaped_counter.fetch_add(n, Ordering::SeqCst);
            n
        })
        .expect("start reaper");

        let reaped = crate::test_support::wait_until(Duration::from_secs(3), || {
            reaped_total.load(Ordering::SeqCst) >= 1
        });
        assert!(
            reaped,
            "runtime-resource-reaper must evict expired devmap mcp clients without new acquire() calls"
        );

        let stop_start = std::time::Instant::now();
        reaper.stop();
        assert!(
            stop_start.elapsed() < crate::test_support::coverage_relaxed(Duration::from_secs(2)),
            "reaper stop must wake promptly via condvar"
        );
        // After reaping, the pool should already be empty.
        assert_eq!(crate::devmap::serve::clear_mcp_client_pool(), 0);
    }

    #[test]
    fn lib_run_event_exit_stops_reaper_and_clears_mcp_client_pool() {
        let src = include_str!("lib.rs");
        let exit_block = src
            .split("if matches!(event, tauri::RunEvent::Exit)")
            .nth(1)
            .and_then(|s| s.split("desktop::handle_run_event").next())
            .expect("RunEvent::Exit block in lib.rs");
        assert!(
            exit_block.contains("clear_mcp_client_pool()"),
            "RunEvent::Exit must invoke devmap::serve::clear_mcp_client_pool()"
        );
        assert!(
            exit_block.contains("RuntimeResourceReaper"),
            "RunEvent::Exit must stop the managed RuntimeResourceReaper"
        );
    }
}
