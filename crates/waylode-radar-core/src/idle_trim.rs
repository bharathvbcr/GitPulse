//! Headless SQLite idle trim helper shared between `waylode-radar-core` and
//! `src-tauri`.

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
