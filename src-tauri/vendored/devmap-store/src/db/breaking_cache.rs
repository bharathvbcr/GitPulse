//! Generation-keyed SQLite caching for `dc-breaking-check`.
//!
//! Stores two caches:
//! 1. `breaking_file_decl_cache`: per-file declaration hash snapshots keyed by
//!    `(file_path, content_sha256, extractor_mode)`, where the last column also
//!    holds the extractor's version. Unchanged files across
//!    stacked or rebased PRs reuse cached declarations without re-parsing.
//! 2. `breaking_range_verdict_cache`: evaluated commit-range verdicts keyed by
//!    `(base_sha, head_sha, generation_id, extractor_mode)`.
//!
//! Cache writes on a read-only [`Store`] return `Ok(false)` rather than failing
//! with `SQLITE_READONLY`, so read-only embedders can still query cached rows
//! without crashing when a cache miss occurs.

use rusqlite::{params, ErrorCode, OptionalExtension, Result};

use super::{lock_conn, Store};

fn is_readonly_or_missing_table(err: &rusqlite::Error) -> bool {
    match err {
        rusqlite::Error::SqliteFailure(sqlite_err, msg) => {
            if matches!(
                sqlite_err.code,
                ErrorCode::ReadOnly | ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked
            ) {
                return true;
            }
            msg.as_deref()
                .map(|m| m.contains("no such table") || m.contains("readonly"))
                .unwrap_or(false)
        }
        _ => false,
    }
}

impl Store {
    /// Look up cached serialized symbol declarations for `(file_path, content_sha256, extractor_mode)`.
    pub fn get_breaking_file_decls(
        &self,
        file_path: &str,
        content_sha256: &str,
        extractor_mode: &str,
    ) -> Result<Option<String>> {
        let conn = lock_conn(&self.conn)?;
        match conn
            .query_row(
                "SELECT symbols_json
                 FROM breaking_file_decl_cache
                 WHERE file_path = ?1 AND content_sha256 = ?2 AND extractor_mode = ?3",
                params![file_path, content_sha256, extractor_mode],
                |row| row.get(0),
            )
            .optional()
        {
            Ok(val) => Ok(val),
            Err(err) if is_readonly_or_missing_table(&err) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Store serialized symbol declarations for `(file_path, content_sha256, extractor_mode)`.
    /// Returns `Ok(true)` if persisted, or `Ok(false)` if the store is read-only.
    pub fn put_breaking_file_decls(
        &self,
        file_path: &str,
        content_sha256: &str,
        extractor_mode: &str,
        symbols_json: &str,
    ) -> Result<bool> {
        let conn = lock_conn(&self.conn)?;
        match conn.execute(
            "INSERT OR REPLACE INTO breaking_file_decl_cache
                (file_path, content_sha256, extractor_mode, symbols_json)
             VALUES (?1, ?2, ?3, ?4)",
            params![file_path, content_sha256, extractor_mode, symbols_json],
        ) {
            Ok(_) => Ok(true),
            Err(err) if is_readonly_or_missing_table(&err) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// Look up a cached range breaking-change verdict JSON for
    /// `(base_sha, head_sha, generation_id, extractor_mode)`.
    pub fn get_breaking_range_verdict(
        &self,
        base_sha: &str,
        head_sha: &str,
        generation_id: u32,
        extractor_mode: &str,
    ) -> Result<Option<String>> {
        let conn = lock_conn(&self.conn)?;
        match conn
            .query_row(
                "SELECT verdict_json
                 FROM breaking_range_verdict_cache
                 WHERE base_sha = ?1
                   AND head_sha = ?2
                   AND generation_id = ?3
                   AND extractor_mode = ?4",
                params![base_sha, head_sha, generation_id, extractor_mode],
                |row| row.get(0),
            )
            .optional()
        {
            Ok(val) => Ok(val),
            Err(err) if is_readonly_or_missing_table(&err) => Ok(None),
            Err(err) => Err(err),
        }
    }

    /// Store a range breaking-change verdict JSON for
    /// `(base_sha, head_sha, generation_id, extractor_mode)`.
    /// Returns `Ok(true)` if persisted, or `Ok(false)` if the store is read-only.
    pub fn put_breaking_range_verdict(
        &self,
        base_sha: &str,
        head_sha: &str,
        generation_id: u32,
        extractor_mode: &str,
        verdict_json: &str,
    ) -> Result<bool> {
        let conn = lock_conn(&self.conn)?;
        match conn.execute(
            "INSERT OR REPLACE INTO breaking_range_verdict_cache
                (base_sha, head_sha, generation_id, extractor_mode, verdict_json)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                base_sha,
                head_sha,
                generation_id,
                extractor_mode,
                verdict_json
            ],
        ) {
            Ok(_) => Ok(true),
            Err(err) if is_readonly_or_missing_table(&err) => Ok(false),
            Err(err) => Err(err),
        }
    }

    /// Return the stamped `PRAGMA user_version` of this store connection.
    pub fn schema_user_version(&self) -> Result<i32> {
        let conn = lock_conn(&self.conn)?;
        conn.query_row("PRAGMA user_version", [], |row| row.get(0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breaking_cache_roundtrip_and_generation_isolation() {
        let store = Store::open_in_memory().expect("in-memory store");
        assert_eq!(
            store.schema_user_version().unwrap(),
            crate::schema::CURRENT_SCHEMA_VERSION
        );
        assert!(store
            .get_breaking_file_decls("src/a.rs", "sha1", "treesitter")
            .unwrap()
            .is_none());

        assert!(store
            .put_breaking_file_decls("src/a.rs", "sha1", "treesitter", "[{\"name\":\"foo\"}]")
            .unwrap());
        assert_eq!(
            store
                .get_breaking_file_decls("src/a.rs", "sha1", "treesitter")
                .unwrap()
                .as_deref(),
            Some("[{\"name\":\"foo\"}]")
        );
        // Different extractor mode or content hash misses.
        assert!(store
            .get_breaking_file_decls("src/a.rs", "sha1", "fallback")
            .unwrap()
            .is_none());
        assert!(store
            .get_breaking_file_decls("src/a.rs", "sha2", "treesitter")
            .unwrap()
            .is_none());

        // Range verdict cache keyed by (base_sha, head_sha, generation_id, extractor_mode).
        assert!(store
            .put_breaking_range_verdict("base1", "head1", 7, "treesitter", "{\"verdict\":\"pass\"}")
            .unwrap());
        assert_eq!(
            store
                .get_breaking_range_verdict("base1", "head1", 7, "treesitter")
                .unwrap()
                .as_deref(),
            Some("{\"verdict\":\"pass\"}")
        );
        assert!(store
            .get_breaking_range_verdict("base1", "head1", 8, "treesitter")
            .unwrap()
            .is_none());
    }
}
