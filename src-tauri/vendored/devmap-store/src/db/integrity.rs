//! Recognising a store file whose pages are damaged.
//!
//! Damage inside the full-text index's shadow tables made every remedy the
//! store named fail with the same "database disk image is malformed", while a
//! plain `build` compared hashes, found nothing changed and exited 0 over a
//! store whose search errored. The store now reports it (`status`, through
//! [`Store::search_index_damage`]) and `build` refuses to write to it. Setting a
//! damaged file aside and building again was tried and parked: see
//! `docs/devmap/design/auto-quarantine-parked.md`.

use super::{FtsDamage, Store};

impl Store {
    /// Whether `error`, or anything it wraps, is SQLite's `SQLITE_CORRUPT`.
    ///
    /// By error *code*, never by message: `fts_failure` and `refusal` re-wrap
    /// an error into text, and a substring match on that text would call a
    /// refusal that merely quotes the words "database disk image is malformed"
    /// a damaged file. `SQLITE_NOTADB` is deliberately not included: a file
    /// that is not a database at all may be a file the caller pointed `--db`
    /// at by mistake, and calling that damage is not this function's call.
    pub fn is_database_corrupt(error: &anyhow::Error) -> bool {
        error.chain().any(|cause| {
            cause
                .downcast_ref::<rusqlite::Error>()
                .is_some_and(Self::sqlite_error_is_corrupt)
        })
    }

    /// Whether the damage is confined to the full-text index: the error is the
    /// re-worded read of `nodes_fts` (see [`FtsDamage`]). A store with this
    /// damage still answers every question that does not read the index, so a
    /// caller must not treat the whole file as lost.
    pub fn is_full_text_damage(error: &anyhow::Error) -> bool {
        error.chain().any(|cause| {
            cause
                .downcast_ref::<rusqlite::Error>()
                .is_some_and(Self::sqlite_error_is_full_text_damage)
        })
    }

    /// [`Self::is_full_text_damage`] for an error not yet wrapped, such as the
    /// one a failed open returns.
    pub fn sqlite_error_is_full_text_damage(error: &rusqlite::Error) -> bool {
        matches!(
            error,
            rusqlite::Error::ToSqlConversionFailure(inner)
                if inner.downcast_ref::<FtsDamage>().is_some()
        )
    }

    /// The exact five FTS5 shadow tables backing `nodes_fts`.
    ///
    /// Shared by integrity probing and clean-clone repair so neither can drift
    /// or accidentally match the `nodes_fts_map` view/table.
    pub(super) const FTS_SHADOW_TABLES: [&str; 5] = [
        "nodes_fts_data",
        "nodes_fts_idx",
        "nodes_fts_content",
        "nodes_fts_docsize",
        "nodes_fts_config",
    ];

    /// The five FTS5 shadow tables backing `ask_fts` (schema v32), the BM25
    /// seeding index. Checked and rebuilt alongside `nodes_fts` when present.
    pub(super) const ASK_FTS_SHADOW_TABLES: [&str; 5] = [
        "ask_fts_data",
        "ask_fts_idx",
        "ask_fts_content",
        "ask_fts_docsize",
        "ask_fts_config",
    ];

    /// The five FTS5 shadow tables backing `ask_body_fts` (schema v45), the
    /// bounded symbol body-token BM25 seeding index. Checked and rebuilt
    /// alongside `nodes_fts` and `ask_fts` when present.
    pub(super) const ASK_BODY_FTS_SHADOW_TABLES: [&str; 5] = [
        "ask_body_fts_data",
        "ask_body_fts_idx",
        "ask_body_fts_content",
        "ask_body_fts_docsize",
        "ask_body_fts_config",
    ];

    /// Whether `conn`'s schema has the `ask_fts` index (schema v32 and later).
    pub(super) fn has_ask_fts(conn: &rusqlite::Connection) -> rusqlite::Result<bool> {
        use rusqlite::OptionalExtension;
        Ok(conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'ask_fts'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .is_some())
    }

    /// Whether `conn`'s schema has the `ask_body_fts` index (schema v45 and later).
    pub(super) fn has_ask_body_fts(conn: &rusqlite::Connection) -> rusqlite::Result<bool> {
        use rusqlite::OptionalExtension;
        Ok(conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'ask_body_fts'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
            .is_some())
    }

    /// Deep, read-only integrity check of `nodes_fts` and all five shadow tables,
    /// and of `ask_fts` and its shadow tables when the schema has them.
    ///
    /// Returns `Ok(None)` when healthy, `Ok(Some(detail))` when FTS5 corruption
    /// is detected (B-tree / overflow page damage, unreadable `nodes_fts_config`,
    /// or corrupt non-structure `nodes_fts_data` segment blocks), and `Err(e)`
    /// for non-corruption SQLite errors (such as `SQLITE_BUSY` or `SQLITE_IOERR`).
    ///
    /// Targeted to the full-text indexes and their shadow tables only (never a
    /// full database `PRAGMA integrity_check`), and strictly read-only on `main` so
    /// it works on read-only and immutable connections alike.
    pub(super) fn check_full_text_index_integrity(
        conn: &rusqlite::Connection,
    ) -> rusqlite::Result<Option<String>> {
        use rusqlite::OptionalExtension;

        let is_corrupt = |error: &rusqlite::Error| {
            error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseCorrupt)
        };

        // 1. Construct the virtual table (reads `nodes_fts_config`) and scan its
        //    row count.
        match conn.query_row("SELECT COUNT(*) FROM nodes_fts", [], |row| {
            row.get::<_, i64>(0)
        }) {
            Ok(_) => {}
            Err(error) if is_corrupt(&error) => {
                return Ok(Some(format!("`nodes_fts` could not be read: {error}")));
            }
            Err(error) => return Err(error),
        }
        let has_ask_fts = Self::has_ask_fts(conn)?;
        if has_ask_fts {
            match conn.query_row("SELECT COUNT(*) FROM ask_fts", [], |row| {
                row.get::<_, i64>(0)
            }) {
                Ok(_) => {}
                Err(error) if is_corrupt(&error) => {
                    return Ok(Some(format!("`ask_fts` could not be read: {error}")));
                }
                Err(error) => return Err(error),
            }
        }
        let has_ask_body_fts = Self::has_ask_body_fts(conn)?;
        if has_ask_body_fts {
            match conn.query_row("SELECT COUNT(*) FROM ask_body_fts", [], |row| {
                row.get::<_, i64>(0)
            }) {
                Ok(_) => {}
                Err(error) if is_corrupt(&error) => {
                    return Ok(Some(format!("`ask_body_fts` could not be read: {error}")));
                }
                Err(error) => return Err(error),
            }
        }

        // 2. Verify B-tree structure, cell payloads, and overflow pages on each
        //    present shadow table using SQLite's targeted per-table integrity check.
        for table in Self::FTS_SHADOW_TABLES
            .iter()
            .chain(Self::ASK_FTS_SHADOW_TABLES.iter())
            .chain(Self::ASK_BODY_FTS_SHADOW_TABLES.iter())
        {
            let present = conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1",
                    [table],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?;
            if present.is_none() {
                continue;
            }
            let check = (|| -> rusqlite::Result<Option<String>> {
                let mut stmt = conn.prepare(&format!("PRAGMA integrity_check(\"{table}\")"))?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    let message: String = row.get(0)?;
                    if !message.eq_ignore_ascii_case("ok") {
                        return Ok(Some(format!("`{table}` failed integrity check: {message}")));
                    }
                }
                Ok(None)
            })();
            match check {
                Ok(Some(detail)) => return Ok(Some(detail)),
                Ok(None) => {}
                Err(error) if is_corrupt(&error) => {
                    return Ok(Some(format!("`{table}` could not be read: {error}")));
                }
                Err(error) => return Err(error),
            }
        }

        // 3. Walk every FTS5 inverted-index segment block (`id > 10` in
        //    `nodes_fts_data` and `nodes_fts_idx`) via a temporary `fts5vocab`
        //    virtual table. Logical corruption inside a non-structure block
        //    leaves SQLite's B-tree intact so `PRAGMA integrity_check` returns
        //    "ok", whereas `fts5vocab` decodes every segment leaf page and
        //    surfaces `SQLITE_CORRUPT` on read-only and immutable connections.
        struct TempVocabGuard<'a>(&'a rusqlite::Connection);
        impl Drop for TempVocabGuard<'_> {
            fn drop(&mut self) {
                let _ = self
                    .0
                    .execute_batch("DROP TABLE IF EXISTS temp._devmap_fts5_probe");
            }
        }
        let _vocab_guard = TempVocabGuard(conn);
        let mut indexes = vec!["nodes_fts"];
        if has_ask_fts {
            indexes.push("ask_fts");
        }
        if has_ask_body_fts {
            indexes.push("ask_body_fts");
        }
        for index in indexes {
            let vocab_probe = (|| -> rusqlite::Result<()> {
                conn.execute_batch("DROP TABLE IF EXISTS temp._devmap_fts5_probe")?;
                conn.execute_batch(&format!(
                    "CREATE VIRTUAL TABLE temp._devmap_fts5_probe \
                     USING fts5vocab(main, {index}, row)"
                ))?;
                let _: i64 =
                    conn.query_row("SELECT COUNT(*) FROM temp._devmap_fts5_probe", [], |row| {
                        row.get(0)
                    })?;
                Ok(())
            })();
            match vocab_probe {
                Ok(()) => {}
                Err(error) if is_corrupt(&error) => {
                    return Ok(Some(format!(
                        "`{index}` segment blocks could not be read: {error}"
                    )));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(None)
    }

    /// Whether reading the full-text index ALONE fails with `SQLITE_CORRUPT` or
    /// fails targeted per-table / segment-block integrity verification across
    /// `nodes_fts`, `ask_fts` when present, and their shadow tables.
    ///
    /// This is the evidence a corrupt error needs before it may be called
    /// index damage. A statement that reads the index also reads other tables
    /// (`payload_nodes`, `file_rows`, `paths`), so its failure says nothing about
    /// which of them is damaged; a probe that touches only the index does.
    pub(super) fn full_text_index_unreadable(conn: &rusqlite::Connection) -> bool {
        matches!(Self::check_full_text_index_integrity(conn), Ok(Some(_)))
    }

    /// The verdict on a corrupt error from a statement that reads `nodes_fts`
    /// among other tables: index damage (typed, with the repair) only if the
    /// index alone cannot be read, otherwise the error unchanged, which is
    /// damage to the file as a whole. Any error that is not corruption passes
    /// through.
    pub(super) fn fts_verdict(
        conn: &rusqlite::Connection,
        error: rusqlite::Error,
    ) -> rusqlite::Error {
        if error.sqlite_error_code() != Some(rusqlite::ErrorCode::DatabaseCorrupt) {
            return error;
        }
        if Self::full_text_index_unreadable(conn) {
            super::fts_failure(error)
        } else {
            error
        }
    }

    /// Validate the schema of a connection just opened, telling a store whose
    /// only fault is its full-text index from every other fault.
    ///
    /// `Ok(None)`: valid. `Ok(Some(typed))`: invalid, and the damage is the
    /// index's alone (the index cannot be read, and every other check passes
    /// without it); `typed` is the full-text error a caller can recognise with
    /// [`Self::is_full_text_damage`]. `Err`: anything else, including corruption
    /// the index does not account for; never served.
    pub(super) fn validate_schema_naming_index_damage(
        conn: &rusqlite::Connection,
    ) -> rusqlite::Result<Option<rusqlite::Error>> {
        match Self::validate_schema(conn) {
            Ok(()) => Ok(None),
            Err(error)
                if error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseCorrupt) =>
            {
                if Self::full_text_index_unreadable(conn)
                    && Self::validate_schema_without_full_text(conn).is_ok()
                {
                    Ok(Some(super::fts_failure(error)))
                } else {
                    Err(error)
                }
            }
            Err(error) => Err(error),
        }
    }

    /// [`Self::is_database_corrupt`] for an error not yet wrapped.
    ///
    /// A corrupt read of the full-text index arrives re-worded as a
    /// [`FtsDamage`] that keeps the SQLite error as its source; it is damage
    /// by construction, so it answers here too.
    pub fn sqlite_error_is_corrupt(error: &rusqlite::Error) -> bool {
        error.sqlite_error_code() == Some(rusqlite::ErrorCode::DatabaseCorrupt)
            || matches!(
                error,
                rusqlite::Error::ToSqlConversionFailure(inner)
                    if inner.downcast_ref::<FtsDamage>().is_some()
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corruption_is_recognised_by_code_and_not_by_the_words() {
        let corrupt = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
            Some("database disk image is malformed".into()),
        );
        assert!(Store::is_database_corrupt(
            &anyhow::Error::from(corrupt).context("while building")
        ));
        // A refusal that merely quotes the message is not damage.
        let quoted = anyhow::anyhow!("note: database disk image is malformed (quoted from a log)");
        assert!(!Store::is_database_corrupt(&quoted));
        let busy = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            None,
        );
        assert!(!Store::is_database_corrupt(&anyhow::Error::from(busy)));
        // A corrupt read of the full-text index is re-worded for the reader and
        // is still damage, through the anyhow chain a tool call carries.
        let corrupt = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CORRUPT),
            Some("database disk image is malformed".into()),
        );
        let reworded = crate::db::fts_failure(corrupt);
        assert!(Store::sqlite_error_is_corrupt(&reworded));
        assert!(Store::is_database_corrupt(
            &anyhow::Error::from(reworded).context("devmap_search")
        ));
        // Any other error passes through fts_failure unchanged and is not damage.
        let busy = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            None,
        );
        assert!(!Store::sqlite_error_is_corrupt(&crate::db::fts_failure(
            busy
        )));
        // A file that is not a database at all is not called damage on this evidence.
        let not_a_db = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_NOTADB),
            None,
        );
        assert!(!Store::is_database_corrupt(&anyhow::Error::from(not_a_db)));
    }
}
