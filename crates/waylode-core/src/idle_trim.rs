//! Bounded idle memory trimming for SQLite connections and OS allocators.

const WAL_CHECKPOINT_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(50);

/// Best-effort bounded idle trim on an already-open SQLite connection.
pub fn trim_sqlite_connection(conn: &rusqlite::Connection) -> bool {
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

/// Asks the platform memory allocator to release idle heap pages back to the OS.
pub fn trim_os_allocator() -> bool {
    #[cfg(target_os = "macos")]
    {
        extern "C" {
            fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
        }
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
