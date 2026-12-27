use super::{
    missing_declared_indexes_error, refusal, unsupported_schema_error, MissingDeclaredIndexes,
    Store, UnsupportedSchema, REQUIRED_SCHEMA,
};
use crate::schema::{
    declared_index_names, declared_index_statements, without_indexes_on_views, BUILD_HISTORY_TABLE,
    COVERAGE_GAPS_TABLE, CREATE_SCHEMA_V3, CURRENT_SCHEMA_VERSION, DELTA_REUSE_TABLES,
    FTS_INTEGRITY_WATERMARK_TABLE, FULL_TEXT_COMPACTION_TABLE, GENERATION_ANALYSIS_META_TABLE,
    MIGRATION_V10_TO_V11, MIGRATION_V11_TO_V12, MIGRATION_V12_TO_V13, MIGRATION_V14_TO_V15,
    MIGRATION_V15_TO_V16, MIGRATION_V16_TO_V17, MIGRATION_V17_TO_V18_BACKFILL_EDGES,
    MIGRATION_V17_TO_V18_BACKFILL_UNRESOLVED, MIGRATION_V17_TO_V18_RENAME_EDGES,
    MIGRATION_V17_TO_V18_RENAME_UNRESOLVED, MIGRATION_V18_TO_V19, MIGRATION_V19_TO_V20,
    MIGRATION_V20_TO_V21, MIGRATION_V21_TO_V22, MIGRATION_V23_TO_V24, MIGRATION_V25_TO_V26,
    MIGRATION_V26_TO_V27, MIGRATION_V27_TO_V28, MIGRATION_V28_TO_V29, MIGRATION_V29_TO_V30,
    MIGRATION_V30_TO_V31, MIGRATION_V31_TO_V32, MIGRATION_V32_TO_V33, MIGRATION_V33_TO_V34,
    MIGRATION_V34_TO_V35, MIGRATION_V35_TO_V36, MIGRATION_V36_TO_V37_TABLE, MIGRATION_V37_TO_V38,
    MIGRATION_V38_TO_V39, MIGRATION_V39_TO_V40, MIGRATION_V39_TO_V40_BYTES_COLUMN,
    MIGRATION_V3_TO_V4, MIGRATION_V40_TO_V41, MIGRATION_V41_TO_V42, MIGRATION_V42_TO_V43,
    MIGRATION_V43_TO_V44, MIGRATION_V44_TO_V45, MIGRATION_V4_TO_V5,
    MIGRATION_V4_TO_V5_EDGE_INDEXES, MIGRATION_V5_TO_V6, MIGRATION_V6_TO_V7, MIGRATION_V7_TO_V8,
    MIGRATION_V8_TO_V9, MIGRATION_V9_TO_V10, MIN_READER_SCHEMA_VERSION, READER_COMPAT_TABLE,
    SEED_REBIND_TABLE, SKIPPED_SCHEMA_VERSIONS, V47_EDGE_BACKFILL, V47_EDGE_SWAP, V47_EDGE_TABLES,
    V47_LEDGER_INDEXES, V47_LEDGER_SWAP, V47_LEDGER_TABLES, V47_LITERAL_INDEXES,
    V47_PAYLOAD_BACKFILL, V47_PAYLOAD_SWAP, V47_PAYLOAD_TABLES, V47_PAYLOAD_VERSION_INDEX,
    V47_SYMBOL_TEXTS, V48_DEAD_BACKFILL, V48_DEAD_SWAP, V48_TABLES, VALIDITY_RANGE_TABLES,
};
use rusqlite::OptionalExtension;
use rusqlite::{params, Connection, Result, TransactionBehavior};
use std::path::Path;

impl Store {
    pub(super) fn has_column(conn: &Connection, table: &str, column: &str) -> Result<bool> {
        let mut stmt = conn.prepare(&format!("PRAGMA table_info(\"{table}\")"))?;
        let mut names = stmt.query_map([], |row| row.get::<_, String>(1))?;
        names.try_fold(false, |found, name| Ok(found || name? == column))
    }

    /// The v27 rung: the dead-row evidence columns, added only when absent.
    ///
    /// Probed for the reason every `ADD COLUMN` rung here is: the statement is
    /// not repeatable, and the ladder must be re-entrant — racing openers of a
    /// mid-chain store, and a store walked up from an old version through
    /// batches that already recreated the table, both reach this rung on a
    /// table that may have the columns. The three are added by one batch, so
    /// the first is the probe for all of them.
    fn add_dead_evidence_columns(conn: &Connection) -> Result<()> {
        if !Self::has_column(conn, "generation_dead_symbols", "evidence_sites")? {
            conn.execute_batch(MIGRATION_V26_TO_V27)?;
        }
        Ok(())
    }

    /// Whether `name` exists and is a base table rather than a view.
    ///
    /// The migration chain runs over both a genuine old store and a
    /// freshly-created one carrying the current shape, so a step that is legal
    /// only against a table has to ask. Absent counts as "not a table": a step
    /// guarded by this must be skipped when its target does not exist either.
    /// Whether `name` names anything at all — table, view or index.
    ///
    /// [`Self::relation_is_table`] cannot answer this: it reads absent and view
    /// as the same "no", which is right for a step that only works on a table
    /// and wrong for one that must be skipped when the relation exists *in any
    /// shape*. `MIGRATION_V8_TO_V9` is the second kind.
    fn relation_exists(conn: &Connection, name: &str) -> Result<bool> {
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE name = ?1",
            params![name],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    pub(super) fn relation_is_table(conn: &Connection, name: &str) -> Result<bool> {
        let kind: Option<String> = conn
            .query_row(
                "SELECT type FROM sqlite_master WHERE name = ?1",
                params![name],
                |row| row.get(0),
            )
            .optional()?;
        Ok(kind.as_deref() == Some("table"))
    }

    /// Recreate every index the fresh schema declares, before the gate below
    /// demands them.
    ///
    /// The ladder runs only the rungs above a store's stamp, and an index
    /// added to the fresh schema *within* a version number is on none of them.
    /// This repository's own store — v17 from a build whose v17 had no
    /// `idx_file_payloads_cache_identity` — walked 17→18→19 and was refused by
    /// the gate, whose remedy was `devmap build`: the command that had just
    /// refused. Every statement is `IF NOT EXISTS`, so on a complete store
    /// this is a handful of catalogue lookups.
    fn heal_declared_indexes(conn: &Connection) -> Result<()> {
        for statement in declared_index_statements() {
            conn.execute_batch(&statement)?;
        }
        Ok(())
    }

    /// Record which reader schemas can read this store
    /// ([`MIN_READER_SCHEMA_VERSION`]). Run by every writer open, on the fresh
    /// path and at the end of the ladder, inside the migration transaction.
    ///
    /// Overwritten rather than kept: only the binary that stamped the current
    /// `user_version` knows what its own bump means, and a writer that reached
    /// this point is exactly that binary — a newer store is refused before it.
    /// The `WHERE` keeps an already-correct row from dirtying a page on every
    /// open.
    pub(super) fn stamp_reader_compat(conn: &Connection) -> Result<()> {
        conn.execute_batch(READER_COMPAT_TABLE)?;
        conn.execute(
            "INSERT INTO reader_compat (singleton, min_reader_schema) VALUES (1, ?1)
             ON CONFLICT (singleton) DO UPDATE SET min_reader_schema = excluded.min_reader_schema
             WHERE min_reader_schema IS NOT excluded.min_reader_schema",
            params![MIN_READER_SCHEMA_VERSION],
        )?;
        Ok(())
    }

    /// The floor a writer recorded in this store, or `None` when it records
    /// none — a store written before [`READER_COMPAT_TABLE`] existed.
    ///
    /// A row that is present but unusable (several rows, a floor below 3, a
    /// floor above the store's own stamp) is a refusal, never `None`: a missing
    /// floor means "exact match", which is safe, but a damaged one must not be
    /// silently treated as missing.
    pub(super) fn recorded_reader_floor(conn: &Connection, stamped: i32) -> Result<Option<i32>> {
        if !Self::relation_is_table(conn, "reader_compat")? {
            return Ok(None);
        }
        let floors: Vec<rusqlite::types::Value> = {
            let mut stmt = conn.prepare("SELECT min_reader_schema FROM reader_compat")?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            rows.collect::<Result<_>>()?
        };
        let floor = match floors.as_slice() {
            [] => return Ok(None),
            [rusqlite::types::Value::Integer(floor)] => *floor,
            [other] => {
                return Err(refusal(format!(
                    "reader_compat.min_reader_schema is {other:?}, not an integer; refusing a \
                     floor this binary cannot read"
                )))
            }
            many => {
                return Err(refusal(format!(
                    "reader_compat holds {} rows; refusing an ambiguous reader floor",
                    many.len()
                )))
            }
        };
        if floor < 3 || floor > i64::from(stamped) {
            return Err(refusal(format!(
                "reader_compat.min_reader_schema = {floor} is outside 3..={stamped} for a store \
                 at schema {stamped}; refusing a floor that cannot be true"
            )));
        }
        Ok(Some(floor as i32))
    }

    /// Run a rung that indexes the row tables.
    ///
    /// A store stamped below v47 may already carry its views (every rung is
    /// re-entrant), and `CREATE INDEX IF NOT EXISTS` on a view is an error, not
    /// a no-op. Those indexes exist on the tables behind the views, or
    /// [`Self::heal_declared_indexes`] puts them there.
    fn index_row_tables(conn: &Connection, batch: &str) -> Result<()> {
        if Self::relation_is_table(conn, "ledger_rows")? {
            conn.execute_batch(&without_indexes_on_views(batch))
        } else {
            conn.execute_batch(batch)
        }
    }

    /// The v28 rung: move nodes, literals, full-text rows, file membership and
    /// digests onto payloads and validity ranges ([`MIGRATION_V27_TO_V28`]).
    ///
    /// Guarded on the shape rather than the stamp, like the v22 rung: a store
    /// whose `generation_nodes` is already a view has had this rung applied,
    /// and re-running it would read tables it no longer has.
    ///
    /// This rung moves rows, so it counts them. The latest generation's symbol,
    /// literal, file and digest rows are counted through the v27 tables before
    /// and through the v28 views after, and any difference refuses the whole
    /// migration. Every statement is in the caller's one transaction, so the
    /// refusal leaves the v27 store as it was. Only the latest generation is
    /// compared: an older retained generation may name a payload the newest
    /// also names, and a payload stores one copy of its rows.
    fn migrate_to_v28(conn: &Connection) -> Result<()> {
        if !Self::relation_is_table(conn, "generation_nodes")? {
            // Applied already. A store re-stamped to an early version and walked
            // up has re-run `CREATE_SCHEMA_V3` over it, which recreates the
            // identity index v28 replaced; left in place it would refuse a
            // second payload under one key, which is what v28 exists to store.
            conn.execute_batch("DROP INDEX IF EXISTS idx_file_payloads_identity;")?;
            return Ok(());
        }
        let counts = |conn: &Connection| -> Result<Option<[i64; 4]>> {
            let latest: Option<i64> =
                conn.query_row("SELECT MAX(id) FROM generations", [], |row| row.get(0))?;
            let Some(latest) = latest else {
                return Ok(None);
            };
            let mut counted = [0i64; 4];
            for (slot, relation) in [
                "generation_nodes",
                "generation_literals",
                "generation_file_rows",
                "generation_file_digests",
            ]
            .iter()
            .enumerate()
            {
                counted[slot] = conn.query_row(
                    &format!("SELECT COUNT(*) FROM {relation} WHERE generation_id = ?1"),
                    params![latest],
                    |row| row.get(0),
                )?;
            }
            Ok(Some(counted))
        };
        let before = counts(conn)?;
        conn.execute_batch(MIGRATION_V27_TO_V28)?;
        Self::backfill_payload_digests(conn)?;
        let after = counts(conn)?;
        if before != after {
            return Err(refusal(format!(
                "moving the store to schema 28 changed the latest generation's rows \
                 (nodes, literals, file rows, digests): {before:?} before, {after:?} after; \
                 the store has been left unmigrated"
            )));
        }
        Ok(())
    }

    /// Give every payload a v27 store holds the digest the writer would have
    /// stamped on it, computed from the documents as stored.
    ///
    /// A payload left at the empty digest would never match an extraction in
    /// hand, so the first `--full` after the migration would write a second
    /// copy of every file's payload and rows. One row at a time, so the
    /// migration holds one payload's documents and not the store's.
    fn backfill_payload_digests(conn: &Connection) -> Result<()> {
        let ids: Vec<i64> = conn
            .prepare("SELECT payload_id FROM file_payloads WHERE payload_digest = x''")?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_>>()?;
        // The extraction is read through the codec: a store that is being
        // walked up from v27 holds text here, and one re-stamped down from v29
        // holds frames. The digest covers the text either way, so a payload
        // keeps the identity it had before it was compressed.
        let mut read = conn.prepare(
            "SELECT fp.parse_outcome_json, fp.engine_json, fp.extraction_json, pa.path
               FROM file_payloads fp JOIN paths pa ON pa.id = fp.file_id
              WHERE fp.payload_id = ?1",
        )?;
        let mut stamp =
            conn.prepare("UPDATE file_payloads SET payload_digest = ?2 WHERE payload_id = ?1")?;
        for id in ids {
            let digest = read.query_row(params![id], |row| {
                let path: String = row.get(3)?;
                let extraction = crate::payload_codec::decode_value(row.get_ref(2)?, &path)?;
                Ok(crate::db::payload_digest(
                    &row.get::<_, String>(0)?,
                    &row.get::<_, String>(1)?,
                    &extraction,
                ))
            })?;
            stamp.execute(params![id, digest.as_slice()])?;
        }
        Ok(())
    }

    /// The v29 rung: store every payload's extraction compressed and give every
    /// payload its `entry_wiring_json` ([`MIGRATION_V28_TO_V29`]).
    ///
    /// Refuses, leaving the v28 store whole (the caller's one transaction
    /// rolls back), when any payload could not be converted: a store being
    /// migrated is converted entirely or not at all, and the remedy for a store
    /// that holds a document nothing can read is to move or delete it and run
    /// `devmap build`.
    fn migrate_to_v29(conn: &Connection) -> Result<()> {
        let payloads: i64 =
            conn.query_row("SELECT COUNT(*) FROM file_payloads", [], |row| row.get(0))?;
        let unconverted = Self::heal_extraction_encoding(conn)?;
        if let Some((path, reason)) = unconverted.first() {
            return Err(refusal(format!(
                "moving the store to schema 29 could not convert {} of {payloads} stored \
                 extractions, the first for {path}: {reason}; the store has been left unmigrated",
                unconverted.len()
            )));
        }
        // The invariant of the rung, checked rather than inferred from the pass
        // having returned nothing: every payload is a frame with its entry wiring.
        let left: i64 = conn.query_row(
            "SELECT COUNT(*) FROM file_payloads
              WHERE typeof(extraction_json) <> 'blob' OR entry_wiring_json IS NULL",
            [],
            |row| row.get(0),
        )?;
        if left != 0 {
            return Err(refusal(format!(
                "moving the store to schema 29 left {left} of {payloads} payloads uncompressed \
                 or without entry wiring; the store has been left unmigrated"
            )));
        }
        Ok(())
    }

    /// The v30 rung: record the active corpus-policy rule-set stamp on each
    /// generation (`generations.policy_rule_set`, [`MIGRATION_V29_TO_V30`]).
    fn migrate_to_v30(conn: &Connection) -> Result<()> {
        if !Self::has_column(conn, "generations", "policy_rule_set")? {
            conn.execute_batch(MIGRATION_V29_TO_V30)?;
        }
        Ok(())
    }

    /// The v31 rung: add the live-source index and the partial
    /// `source_symbol` index on `unresolved_rows` ([`MIGRATION_V30_TO_V31`]).
    fn migrate_to_v31(conn: &Connection) -> Result<()> {
        Self::index_row_tables(conn, MIGRATION_V30_TO_V31)
    }

    /// The v32 rung: create `ask_fts` and backfill pre-tokenized symbol names,
    /// qualified names, and docstrings one payload at a time.
    fn migrate_to_v32(conn: &Connection) -> Result<()> {
        conn.execute_batch(MIGRATION_V31_TO_V32)?;
        Self::backfill_ask_fts(conn)?;
        Ok(())
    }

    /// Populate `ask_fts` for every stored payload, reading one payload at a
    /// time so migration and `repair_fts` never hold the whole corpus's
    /// extractions in memory.
    pub(super) fn backfill_ask_fts(conn: &Connection) -> Result<()> {
        use crate::ask_fts::{tokenize_for_fts, MAX_ASK_FTS_DOCSTRING_TOKENS};
        use crate::payload_codec::decode_value;

        #[derive(serde::Deserialize)]
        struct PayloadDocstrings {
            #[serde(default)]
            symbols: Vec<SymbolDocstring>,
        }

        #[derive(serde::Deserialize)]
        struct SymbolDocstring {
            #[serde(default)]
            qualified_name: String,
            #[serde(default)]
            docstring: Option<String>,
        }

        conn.execute("DELETE FROM ask_fts", [])?;

        let payload_ids: Vec<i64> = {
            let mut stmt =
                conn.prepare("SELECT payload_id FROM file_payloads ORDER BY payload_id")?;
            let rows = stmt.query_map([], |row| row.get(0))?;
            rows.collect::<Result<Vec<_>>>()?
        };

        let mut payload_stmt =
            conn.prepare("SELECT extraction_json FROM file_payloads WHERE payload_id = ?1")?;
        let mut nodes_stmt = conn.prepare(
            "SELECT ord_in_file, name, qualified_name
               FROM payload_nodes
              WHERE payload_id = ?1
              ORDER BY ord_in_file",
        )?;
        let mut insert_stmt = conn.prepare(
            "INSERT INTO ask_fts (rowid, name, qualified_name, docstring)
             VALUES (?1, ?2, ?3, ?4)",
        )?;

        for payload_id in payload_ids {
            let nodes: Vec<(usize, String, String)> = {
                let rows = nodes_stmt.query_map(params![payload_id], |row| {
                    Ok((
                        row.get::<_, u32>(0)? as usize,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?;
                rows.collect::<Result<Vec<_>>>()?
            };
            if nodes.is_empty() {
                continue;
            }

            let mut docstrings_by_qname: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            let raw_doc: Option<Result<String>> = payload_stmt
                .query_row(params![payload_id], |row| {
                    decode_value(row.get_ref(0)?, "file_payloads.extraction_json")
                        .map(|cow| cow.into_owned())
                })
                .optional()?
                .map(Ok);
            if let Some(Ok(json_text)) = raw_doc {
                if let Ok(parsed) = serde_json::from_str::<PayloadDocstrings>(&json_text) {
                    for sym in parsed.symbols {
                        if let Some(doc) = sym
                            .docstring
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            docstrings_by_qname.insert(sym.qualified_name, doc.to_string());
                        }
                    }
                }
            }

            for (ord, name, qname) in nodes {
                let rowid = Self::fts_rowid(payload_id, ord)?;
                let name_tok = tokenize_for_fts(&name, None);
                let qname_tok = tokenize_for_fts(&qname, None);
                let doc_tok = docstrings_by_qname
                    .get(&qname)
                    .map(|doc| tokenize_for_fts(doc, Some(MAX_ASK_FTS_DOCSTRING_TOKENS)))
                    .unwrap_or_default();
                insert_stmt.execute(params![rowid, name_tok, qname_tok, doc_tok])?;
            }
        }
        Ok(())
    }

    /// The v33 rung: create the precomputed edge-snapshot and generation status
    /// summary tables ([`MIGRATION_V32_TO_V33`]).
    fn migrate_to_v33(conn: &Connection) -> Result<()> {
        Self::index_row_tables(conn, MIGRATION_V32_TO_V33)?;
        Ok(())
    }

    /// The v34 rung: create `payload_routes` ([`MIGRATION_V33_TO_V34`]) and
    /// backfill it from existing `file_payloads` rows.
    fn migrate_to_v34(conn: &Connection) -> Result<()> {
        #[derive(serde::Deserialize)]
        struct ExtractionRoutesOnly {
            #[serde(default)]
            routes: Vec<devmap_extract::model::ExtractedRoute>,
        }

        conn.execute_batch(MIGRATION_V33_TO_V34)?;
        let payloads: Vec<(i64, String)> = {
            let mut stmt = conn.prepare(
                "SELECT fp.payload_id, pa.path
                   FROM file_payloads fp
                   JOIN paths pa ON pa.id = fp.file_id
                  ORDER BY fp.payload_id",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<Result<Vec<_>>>()?
        };
        let mut read =
            conn.prepare("SELECT extraction_json FROM file_payloads WHERE payload_id = ?1")?;
        let mut clear = conn.prepare("DELETE FROM payload_routes WHERE payload_id = ?1")?;
        let mut insert = conn.prepare(
            "INSERT INTO payload_routes
                (payload_id, ord_in_file, node_id, path_pattern, http_method,
                 framework, span_start, span_end, middleware_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        )?;
        for (payload_id, path) in payloads {
            let doc = read.query_row(params![payload_id], |row| {
                crate::payload_codec::decode_value(row.get_ref(0)?, &path)
                    .map(std::borrow::Cow::into_owned)
            })?;
            let parsed: ExtractionRoutesOnly = serde_json::from_str(&doc).map_err(|error| {
                refusal(format!(
                    "moving the store to schema 34 could not decode routes for payload \
                     {payload_id} ({path}): {error}"
                ))
            })?;
            if parsed.routes.is_empty() {
                continue;
            }
            clear.execute(params![payload_id])?;
            for (ord_in_file, route) in parsed.routes.iter().enumerate() {
                let node_id = route.node_id(&path);
                let middleware_json =
                    super::serialize_route_middleware(route.middleware.as_deref())?;
                insert.execute(params![
                    payload_id,
                    ord_in_file as i64,
                    node_id,
                    route.path_pattern,
                    route.http_method,
                    route.framework,
                    i64::try_from(route.span.start_byte).map_err(|error| {
                        rusqlite::Error::ToSqlConversionFailure(Box::new(error))
                    })?,
                    i64::try_from(route.span.end_byte).map_err(|error| {
                        rusqlite::Error::ToSqlConversionFailure(Box::new(error))
                    })?,
                    middleware_json,
                ])?;
            }
        }
        Ok(())
    }

    /// The v35 rung: create the breaking-change declaration and range verdict
    /// cache tables ([`MIGRATION_V34_TO_V35`]).
    fn migrate_to_v35(conn: &Connection) -> Result<()> {
        conn.execute_batch(MIGRATION_V34_TO_V35)
    }

    /// The v36 rung: create normalized architectural layer, subsystem,
    /// file-to-subsystem membership, and cross-subsystem edge tables
    /// ([`MIGRATION_V35_TO_V36`]).
    fn migrate_to_v36(conn: &Connection) -> Result<()> {
        conn.execute_batch(MIGRATION_V35_TO_V36)
    }

    /// The v37 rung: add `payload_nodes.body_sketch` and the payload-scoped
    /// `payload_clone_blocks` table.
    fn migrate_to_v37(conn: &Connection) -> Result<()> {
        if !Self::has_column(conn, "payload_nodes", "body_sketch")? {
            conn.execute("ALTER TABLE payload_nodes ADD COLUMN body_sketch BLOB", [])?;
        }
        conn.execute_batch(MIGRATION_V36_TO_V37_TABLE)?;
        Ok(())
    }

    /// The v38 rung: add nullable structural summary columns on `build_history`
    /// ([`MIGRATION_V37_TO_V38`]).
    fn migrate_to_v38(conn: &Connection) -> Result<()> {
        if !Self::has_column(conn, "build_history", "subsystem_cycles")? {
            conn.execute_batch(MIGRATION_V37_TO_V38)?;
        }
        Ok(())
    }

    /// The v39 rung: create generation-scoped package boundary tables
    /// ([`MIGRATION_V38_TO_V39`]).
    fn migrate_to_v39(conn: &Connection) -> Result<()> {
        conn.execute_batch(MIGRATION_V38_TO_V39)
    }

    /// The v40 rung: create `payload_route_sites` and `idx_payload_nodes_name`
    /// ([`MIGRATION_V39_TO_V40`]) and add nullable `file_payloads.route_sites_bytes`
    /// ([`MIGRATION_V39_TO_V40_BYTES_COLUMN`]). Existing pre-v40 payloads keep
    /// `route_sites_bytes = NULL` because durable payloads strip `source_code`,
    /// so `route_map_from_store` falls back cleanly until those payloads are rebuilt.
    fn migrate_to_v40(conn: &Connection) -> Result<()> {
        conn.execute_batch(MIGRATION_V39_TO_V40)?;
        if !Self::has_column(conn, "file_payloads", "route_sites_bytes")? {
            conn.execute_batch(MIGRATION_V39_TO_V40_BYTES_COLUMN)?;
        }
        Ok(())
    }

    /// The v41 rung: create `generation_summary_snapshots` ([`MIGRATION_V40_TO_V41`]).
    fn migrate_to_v41(conn: &Connection) -> Result<()> {
        conn.execute_batch(MIGRATION_V40_TO_V41)?;
        Ok(())
    }

    /// The v42 rung: add nullable test-reachability columns on
    /// `generation_dead_symbols` ([`MIGRATION_V41_TO_V42`]).
    fn migrate_to_v42(conn: &Connection) -> Result<()> {
        if !Self::has_column(conn, "generation_dead_symbols", "test_reachability")? {
            conn.execute_batch(MIGRATION_V41_TO_V42)?;
        }
        Ok(())
    }

    /// The v43 rung: create `generation_scoped_attribution_buckets`
    /// ([`MIGRATION_V42_TO_V43`]).
    fn migrate_to_v43(conn: &Connection) -> Result<()> {
        conn.execute_batch(MIGRATION_V42_TO_V43)?;
        Ok(())
    }

    /// The v44 rung: create precomputed graph-intelligence summary tables
    /// ([`MIGRATION_V43_TO_V44`]).
    fn migrate_to_v44(conn: &Connection) -> Result<()> {
        conn.execute_batch(MIGRATION_V43_TO_V44)?;
        Ok(())
    }

    /// The v45 rung: create `ask_body_fts` ([`MIGRATION_V44_TO_V45`]), refresh
    /// `ask_fts` with whole-plus-split tokens, and backfill bounded per-symbol
    /// body tokens into `ask_body_fts` one payload at a time.
    fn migrate_to_v45(conn: &Connection) -> Result<()> {
        conn.execute_batch(MIGRATION_V44_TO_V45)?;
        Self::backfill_ask_fts(conn)?;
        Self::backfill_ask_body_fts(conn)?;
        Ok(())
    }

    /// The v47 rung: move the row tables' text into dictionaries
    /// ([`V47_LEDGER_TABLES`]).
    ///
    /// Guarded on the shape, like the v22 and v28 rungs: a relation that is
    /// already a view has been moved. Rows are counted before and after and a
    /// difference refuses the migration, whose one transaction then leaves the
    /// v45 store whole.
    fn migrate_to_v47(conn: &Connection) -> Result<()> {
        let refuse_lost_rows = |moved: &[(&str, &str)]| -> Result<()> {
            for (old, new) in moved {
                let (before, after): (i64, i64) = conn.query_row(
                    &format!("SELECT (SELECT COUNT(*) FROM {old}), (SELECT COUNT(*) FROM {new})"),
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?;
                if before != after {
                    return Err(refusal(format!(
                        "moving `{old}` to schema 47 changed its row count: {before} before, \
                         {after} after; the store has been left unmigrated"
                    )));
                }
            }
            Ok(())
        };
        conn.execute_batch(V47_SYMBOL_TEXTS)?;
        if Self::relation_is_table(conn, "unresolved_rows")? {
            conn.execute_batch(V47_LEDGER_TABLES)?;
            super::interned::backfill_ledger(conn)?;
            refuse_lost_rows(&[
                ("unresolved_rows", "ledger_rows"),
                ("unresolved_texts", "ledger_texts"),
            ])?;
            conn.execute_batch(V47_LEDGER_SWAP)?;
            conn.execute_batch(V47_LEDGER_INDEXES)?;
        }
        if Self::relation_is_table(conn, "payload_literals")? {
            conn.execute_batch(V47_PAYLOAD_TABLES)?;
            conn.execute_batch(V47_PAYLOAD_BACKFILL)?;
            refuse_lost_rows(&[
                ("payload_literals", "literal_rows"),
                ("payload_clone_blocks", "clone_block_rows"),
            ])?;
            conn.execute_batch(V47_PAYLOAD_SWAP)?;
            conn.execute_batch(V47_LITERAL_INDEXES)?;
        }
        if Self::relation_is_table(conn, "edge_rows")? {
            conn.execute_batch(V47_EDGE_TABLES)?;
            conn.execute_batch(V47_EDGE_BACKFILL)?;
            refuse_lost_rows(&[("edge_rows", "edge_facts")])?;
            conn.execute_batch(V47_EDGE_SWAP)?;
        }
        // Every pair it held is in `delta_file_state.deps_blob` too.
        conn.execute_batch("DROP TABLE IF EXISTS delta_bucket_deps;")?;
        conn.execute_batch(V47_PAYLOAD_VERSION_INDEX)
    }

    /// The v48 rung: attribution buckets, dead lists and the superseded
    /// analysis documents' copies of them, each held once ([`V48_TABLES`]).
    ///
    /// Guarded on the shape and counted on both sides like the v47 rung: the
    /// dead rows and the buckets of every generation, by generation.
    fn migrate_to_v48(conn: &Connection) -> Result<()> {
        conn.execute_batch(V48_TABLES)?;
        if !Self::relation_is_table(conn, "generation_dead_symbols")? {
            return Ok(());
        }
        let dead_rows = || -> Result<Vec<(i64, i64)>> {
            conn.prepare(
                "SELECT generation_id, COUNT(*) FROM generation_dead_symbols
                  GROUP BY generation_id ORDER BY generation_id",
            )?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect()
        };
        let before = dead_rows()?;
        conn.execute_batch(V48_DEAD_BACKFILL)?;
        conn.execute_batch(V48_DEAD_SWAP)?;
        let after = dead_rows()?;
        if before != after {
            return Err(refusal(format!(
                "moving `generation_dead_symbols` to schema 48 changed its rows per generation: \
                 {before:?} before, {after:?} after; the store has been left unmigrated"
            )));
        }
        crate::attribution_chunks::convert_bucket_rows(conn)?;
        let newest: i64 =
            conn.query_row("SELECT COALESCE(MAX(id), 0) FROM generations", [], |row| {
                row.get(0)
            })?;
        Self::drop_dead_lists_before(conn, newest)
    }

    /// Take the dead-symbol list out of the analysis document of every
    /// generation before `newest`.
    ///
    /// The list is 8.0 of the document's 8.5 MB on this repository, and
    /// `dead_reports` holds it too. Only the newest generation's document is
    /// ever read as a whole summary (`Store::latest_analysis`, in this binary
    /// and in every binary back to the reader floor), so that one keeps it. The
    /// field goes rather than becoming `[]`: a summary without it does not
    /// parse, where an empty list would read as a generation with no dead code.
    pub(super) fn drop_dead_lists_before(conn: &Connection, newest: i64) -> Result<()> {
        conn.execute(
            "UPDATE generations
                SET analysis_json = json_remove(analysis_json, '$.dead_symbols')
              WHERE id < ?1
                AND CASE WHEN json_valid(analysis_json)
                         THEN json_type(analysis_json, '$.dead_symbols') IS NOT NULL
                         ELSE 0 END",
            params![newest],
        )?;
        Ok(())
    }

    /// Populate `ask_body_fts` for every stored payload, reading one file at a
    /// time so migration and `repair_fts` keep memory bounded.
    ///
    /// When the repository's source file is readable on disk under the latest
    /// `repo_root`, body tokens are extracted from each symbol's byte span
    /// (`span_start..span_end`) and capped at `MAX_ASK_FTS_BODY_TOKENS`. When
    /// the source file is unavailable (for example, an in-memory or moved
    /// store), falls back to tokenizing `payload_literals` inside each symbol's
    /// byte span.
    ///
    /// Secret-path files (`devmap_extract::secret::is_secret_path`) are skipped
    /// unconditionally so body tokens from credential files are never read from
    /// disk or stored in `ask_body_fts`.
    pub(super) fn backfill_ask_body_fts(conn: &Connection) -> Result<()> {
        use crate::ask_fts::extract_symbol_body_tokens;

        conn.execute("DELETE FROM ask_body_fts", [])?;

        let repo_root: Option<String> = {
            let rebound: Option<String> = conn
                .query_row(
                    "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'seed_rebind'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .optional()?
                .and_then(|_| {
                    conn.query_row(
                        "SELECT seeded_repo_root FROM seed_rebind WHERE singleton = 1",
                        [],
                        |row| row.get::<_, String>(0),
                    )
                    .optional()
                    .ok()
                    .flatten()
                });
            if rebound.is_some() {
                rebound
            } else if Self::has_column(conn, "generations", "repo_root")? {
                conn.query_row(
                    "SELECT repo_root FROM generations
                      WHERE repo_root IS NOT NULL AND length(repo_root) > 0
                      ORDER BY id DESC
                      LIMIT 1",
                    [],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
            } else {
                None
            }
        };

        let payloads: Vec<(i64, String)> = {
            let mut stmt = conn.prepare(
                "SELECT fp.payload_id, p.path
                   FROM file_payloads fp
                   JOIN paths p ON p.id = fp.file_id
                  ORDER BY fp.payload_id",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            rows.collect::<Result<Vec<_>>>()?
        };

        let mut nodes_stmt = conn.prepare(
            "SELECT ord_in_file, span_start, span_end, kind
               FROM payload_nodes
              WHERE payload_id = ?1
              ORDER BY ord_in_file",
        )?;
        let mut literals_stmt = conn.prepare(
            "SELECT span_start, value
               FROM payload_literals
              WHERE payload_id = ?1
              ORDER BY span_start, line",
        )?;
        let mut insert_stmt = conn.prepare(
            "INSERT INTO ask_body_fts (rowid, body)
             VALUES (?1, ?2)",
        )?;

        for (payload_id, rel_path) in payloads {
            // Secret-path files keep structure (symbols/calls/edges) but must
            // never contribute body tokens to `ask_body_fts`.
            if devmap_extract::secret::is_secret_path(&rel_path) {
                continue;
            }
            let nodes: Vec<(usize, usize, usize, String)> = {
                let rows = nodes_stmt.query_map(params![payload_id], |row| {
                    Ok((
                        row.get::<_, u32>(0)? as usize,
                        usize::try_from(row.get::<_, i64>(1)?.max(0)).unwrap_or(0),
                        usize::try_from(row.get::<_, i64>(2)?.max(0)).unwrap_or(0),
                        row.get::<_, String>(3)?,
                    ))
                })?;
                rows.collect::<Result<Vec<_>>>()?
            };
            if nodes.is_empty() {
                continue;
            }
            let has_non_file_symbols = nodes.iter().any(|(_, _, _, kind)| kind != "File");
            let secret_file = devmap_extract::secret::is_secret_path(&rel_path);

            let disk_source: Option<String> = {
                let candidate = match repo_root.as_deref() {
                    Some(root) if !Path::new(&rel_path).is_absolute() => {
                        Path::new(root).join(&rel_path)
                    }
                    _ => Path::new(&rel_path).to_path_buf(),
                };
                if candidate.is_file() {
                    std::fs::read_to_string(&candidate).ok()
                } else {
                    None
                }
            };

            let fallback_literals: Vec<(usize, String)> = if disk_source.is_none() {
                let rows = literals_stmt.query_map(params![payload_id], |row| {
                    Ok((
                        usize::try_from(row.get::<_, i64>(0)?.max(0)).unwrap_or(0),
                        row.get::<_, String>(1)?,
                    ))
                })?;
                rows.collect::<Result<Vec<_>>>()?
            } else {
                Vec::new()
            };

            for (ord, span_start, span_end, kind) in nodes {
                let rowid = Self::fts_rowid(payload_id, ord)?;
                let body_tok = if secret_file || (kind == "File" && has_non_file_symbols) {
                    String::new()
                } else if let Some(ref src) = disk_source {
                    extract_symbol_body_tokens(src, span_start, span_end)
                } else if !fallback_literals.is_empty() && span_start < span_end {
                    let mut combined = String::new();
                    for (lit_pos, val) in &fallback_literals {
                        if *lit_pos >= span_start && *lit_pos <= span_end {
                            if !combined.is_empty() {
                                combined.push(' ');
                            }
                            combined.push_str(val);
                        }
                    }
                    extract_symbol_body_tokens(&combined, 0, combined.len())
                } else {
                    String::new()
                };
                insert_stmt.execute(params![rowid, body_tok])?;
            }
        }
        Ok(())
    }

    /// Compress every stored extraction that is still text and give every
    /// payload that has none its `entry_wiring_json`, one payload at a time.
    ///
    /// The migration's work and the same-version heal in one function: it
    /// selects only what is not yet converted, so it resumes a pass that was
    /// interrupted, converges a store a writer left half converted, and costs a
    /// single index-free probe when there is nothing to do (`typeof` reads the
    /// record header, not the document). Each compressed document is
    /// decompressed again and compared with the text it came from before it
    /// replaces it, so a conversion that did not round-trip never reaches the
    /// store.
    ///
    /// Returns the payloads it could not convert, `(path, reason)`, and leaves
    /// each as it found it: a document that is not valid JSON or a frame that
    /// will not decompress. The reader refuses those by name when it reaches
    /// them, and the migration refuses the store ([`Self::migrate_to_v29`]), so
    /// the list is never read as "converted".
    fn heal_extraction_encoding(conn: &Connection) -> Result<Vec<(String, String)>> {
        use crate::payload_codec::{
            compress_document, decode_value, entry_wiring_of_document, inflate_document,
        };
        if !Self::has_column(conn, "file_payloads", "entry_wiring_json")? {
            conn.execute_batch(MIGRATION_V28_TO_V29)?;
        }
        let ids: Vec<i64> = conn
            .prepare(
                "SELECT payload_id FROM file_payloads
                  WHERE typeof(extraction_json) <> 'blob' OR entry_wiring_json IS NULL",
            )?
            .query_map([], |row| row.get(0))?
            .collect::<Result<_>>()?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut read = conn.prepare(
            "SELECT fp.extraction_json, pa.path
               FROM file_payloads fp JOIN paths pa ON pa.id = fp.file_id
              WHERE fp.payload_id = ?1",
        )?;
        let mut write = conn.prepare(
            "UPDATE file_payloads SET extraction_json = ?2, entry_wiring_json = ?3
              WHERE payload_id = ?1",
        )?;
        let mut keep_frame =
            conn.prepare("UPDATE file_payloads SET entry_wiring_json = ?2 WHERE payload_id = ?1")?;
        let mut unconverted = Vec::new();
        for id in ids {
            let converted = read.query_row(params![id], |row| {
                let path: String = row.get(1)?;
                let value = row.get_ref(0)?;
                let was_text = matches!(value, rusqlite::types::ValueRef::Text(_));
                let outcome = (|| -> Result<(Option<Vec<u8>>, String)> {
                    let json = decode_value(value, &path)?;
                    let entries = entry_wiring_of_document(&json, &path)?;
                    if !was_text {
                        return Ok((None, entries));
                    }
                    let frame = compress_document(&json)?;
                    if inflate_document(&frame, &path)? != *json {
                        return Err(refusal(format!(
                            "the compressed extraction for {path} did not decompress to the \
                             document it was made from"
                        )));
                    }
                    Ok((Some(frame), entries))
                })();
                Ok((path, outcome))
            })?;
            match converted {
                (_, Ok((Some(frame), entries))) => {
                    write.execute(params![id, frame, entries])?;
                }
                (_, Ok((None, entries))) => {
                    keep_frame.execute(params![id, entries])?;
                }
                (path, Err(error)) => unconverted.push((path, error.to_string())),
            }
        }
        Ok(unconverted)
    }

    /// Give a store stamped 28 by the first v28 prototype the `payload_digest`
    /// column it lacks, and stamp every row that still reads the empty digest.
    ///
    /// Serves stores written by the 480aab5c prototype; no released writer
    /// produced one. The same case as an index added to the fresh schema within
    /// a version number ([`Self::heal_declared_indexes`]): the ladder runs no
    /// rung for a store already at the current version, and the declared index
    /// over the missing column would otherwise fail the open with a bare "no
    /// such column". The digests are stamped from the stored documents, as the
    /// v27 rung does, and the old identity index goes, so the store is the one
    /// a fresh open would have made.
    ///
    /// The stamping runs whether or not the column was just added: a store
    /// that has the column and rows still at the empty digest (a prototype
    /// writer stopped between the two steps) would otherwise open and never
    /// match an extraction in hand, and the next build would write a second
    /// copy of every such payload. A store with every row stamped has nothing
    /// to do and pays one probe.
    fn heal_payload_digest(conn: &Connection) -> Result<()> {
        if !Self::has_column(conn, "file_payloads", "payload_digest")? {
            conn.execute_batch(
                "ALTER TABLE file_payloads ADD COLUMN payload_digest BLOB NOT NULL DEFAULT x'';
                 DROP INDEX IF EXISTS idx_file_payloads_identity;",
            )?;
        }
        Self::backfill_payload_digests(conn)
    }

    fn heal_seed_rebind_table(conn: &Connection) -> Result<()> {
        if !conn.is_readonly(rusqlite::MAIN_DB)? {
            conn.execute_batch(SEED_REBIND_TABLE)?;
        }
        Ok(())
    }

    fn heal_additive_metadata_tables(conn: &Connection) -> Result<()> {
        if !conn.is_readonly(rusqlite::MAIN_DB)? {
            conn.execute_batch(FTS_INTEGRITY_WATERMARK_TABLE)?;
            conn.execute_batch(GENERATION_ANALYSIS_META_TABLE)?;
            conn.execute_batch(FULL_TEXT_COMPACTION_TABLE)?;
            conn.execute_batch(DELTA_REUSE_TABLES)?;
        }
        Ok(())
    }

    /// The raw, validated `seed_rebind` row (`None` when the table is absent or
    /// empty), whether or not it still describes the store.
    pub(super) fn seed_rebind_row(conn: &Connection) -> Result<Option<String>> {
        if !Self::relation_is_table(conn, "seed_rebind")? {
            return Ok(None);
        }
        let rows: Vec<rusqlite::types::Value> = {
            let mut stmt = conn.prepare("SELECT seeded_repo_root FROM seed_rebind")?;
            let mapped = stmt.query_map([], |row| row.get(0))?;
            mapped.collect::<Result<_>>()?
        };
        match rows.as_slice() {
            [] => Ok(None),
            [rusqlite::types::Value::Text(root)] if !root.is_empty() => Ok(Some(root.clone())),
            _ => Err(refusal(
                "seed_rebind row is malformed; run `devmap build` or `devmap seed` to repair",
            )),
        }
    }

    /// Read the seeded worktree `repo_root` override recorded by `rebind_staged`
    /// (`None` when `seed_rebind` is absent or empty), validating that any
    /// stored row is a non-empty string (`F6`, `F8`, Critique 3).
    ///
    /// The override is honoured only while `pending_state.repo_root` agrees with
    /// it. A writer that predates the table never clears `seed_rebind`, so after
    /// a `git worktree move` and an old-devmap rebuild the table would otherwise
    /// outrank every newer root forever; when the two disagree the store has
    /// been re-bound since, and `generations` is the answer.
    pub(super) fn seeded_repo_root_in(conn: &Connection) -> Result<Option<String>> {
        let Some(seeded) = Self::seed_rebind_row(conn)? else {
            return Ok(None);
        };
        let owner: Option<String> = conn
            .query_row(
                "SELECT NULLIF(repo_root, '') FROM pending_state WHERE singleton = 1",
                [],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        Ok((owner.as_deref() == Some(seeded.as_str())).then_some(seeded))
    }

    /// When a seeded store commits or restamps a generation, normalize any
    /// retained donor `generations.repo_root` rows to `owner` and clear
    /// `seed_rebind`.
    pub(super) fn clear_seed_rebind_and_normalize_generations(
        tx: &Connection,
        owner: Option<&str>,
    ) -> Result<()> {
        // Presence of the row, not agreement: a stale row must still be cleared.
        if Self::seed_rebind_row(tx)?.is_some() {
            if let Some(owner) = owner.filter(|s| !s.is_empty()) {
                tx.execute(
                    "UPDATE generations SET repo_root = ?1 WHERE repo_root IS NOT ?1",
                    params![owner],
                )?;
            }
            tx.execute("DELETE FROM seed_rebind", [])?;
        }
        Ok(())
    }

    /// Hand up to `pages` free pages back to the filesystem, or every one for 0,
    /// stepping the pragma to exhaustion (it frees one page per row stepped, and `execute_batch`
    /// steps once). A store whose `auto_vacuum` is not incremental has nothing
    /// to hand back and the pragma is a no-op.
    fn release_free_pages(conn: &Connection, pages: i64) -> Result<()> {
        // A pragma's argument cannot be bound.
        let mut stmt = conn.prepare(&format!("PRAGMA incremental_vacuum({pages})"))?;
        let mut rows = stmt.query([])?;
        while rows.next()?.is_some() {}
        Ok(())
    }

    /// Refuse a store whose schema carries a trigger.
    ///
    /// No version of this schema has ever declared one, so a trigger in
    /// `sqlite_master` was put there by whoever produced the file. It runs with
    /// this process's authority on the next write: one survived `devmap build`
    /// and rewrote what the build stored, another made the build spin. A store
    /// is derived data; the remedy is the one for any untrusted store, to
    /// quarantine it and rebuild.
    pub(super) fn reject_triggers(conn: &Connection) -> Result<()> {
        let trigger: Option<String> = conn
            .query_row(
                "SELECT name FROM sqlite_master WHERE type = 'trigger' LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        match trigger {
            None => Ok(()),
            Some(name) => Err(refusal(format!(
                "the store carries a trigger ({name:?}), which no devmap schema declares; \
                 refusing to run SQL somebody else put in the file — move or delete the \
                 store and run `devmap build`"
            ))),
        }
    }

    /// Refuse a store whose core views are not the ones this binary declares.
    ///
    /// A view is SQL the store runs on every read of it. The column gate
    /// answers for a view as it does for a table — the name and the columns
    /// exist — so a store that redefines `generation_edges` with the same
    /// columns and a `WHERE 0` passes it and answers every question from
    /// nothing, or from rows somebody else chose. The expectation is the
    /// schema's own, the views a fresh store builds, compared with whitespace
    /// collapsed: SQLite keeps the text it was given, so a reflowed definition
    /// is the same view.
    ///
    /// It runs from [`Self::validate_schema`], so after a migration and not
    /// before it: a store below the current schema legitimately carries the
    /// views of its own version until the ladder rebuilds them, and judging it
    /// before that would refuse every store that needs migrating. What the
    /// open reads through a view, it reads after this.
    pub(super) fn reject_redefined_views(conn: &Connection) -> Result<()> {
        for (name, declared) in declared_views() {
            let stored: Option<String> = conn
                .query_row(
                    "SELECT sql FROM sqlite_schema WHERE type = 'view' AND name = ?1",
                    params![name],
                    |row| row.get(0),
                )
                .optional()?;
            // Absent is the required-object gate's refusal to make, with its
            // own remedy; only a view that is present and different is ours.
            if let Some(stored) = stored {
                if collapse_whitespace(&stored) != collapse_whitespace(declared) {
                    return Err(refusal(format!(
                        "the store defines the view {name:?} differently from this binary's \
                         schema; refusing to read through SQL somebody else put in the file — \
                         move or delete the store and run `devmap build`"
                    )));
                }
            }
        }
        Ok(())
    }

    pub(super) fn validate_schema(conn: &Connection) -> Result<()> {
        Self::validate_schema_skipping(conn, &[])
    }

    /// [`Self::validate_schema`] without asking the full-text table for its
    /// columns, which is the one question that reads the index's configuration
    /// and so fails on a damaged index. Everything else is checked as usual;
    /// this is how an open decides that the index is the only thing wrong.
    pub(super) fn validate_schema_without_full_text(conn: &Connection) -> Result<()> {
        Self::validate_schema_skipping(conn, &["nodes_fts", "ask_fts", "ask_body_fts"])
    }

    fn validate_schema_skipping(conn: &Connection, skip: &[&str]) -> Result<()> {
        Self::reject_triggers(conn)?;
        for (table, required_columns) in REQUIRED_SCHEMA {
            if skip.contains(table) {
                continue;
            }
            let object_type: Option<String> = conn
                .query_row(
                    "SELECT type FROM sqlite_master WHERE name = ?1",
                    params![table],
                    |row| row.get(0),
                )
                .optional()?;
            // A view satisfies this contract as fully as a table does, and
            // `generation_files` became one in v17 so that twenty-five read
            // sites could keep asking the same question after its payload moved
            // to a content-addressed table. What this validates is that the
            // *relation* exists and carries the columns readers name — which
            // `PRAGMA table_info` answers for a view exactly as for a table.
            if !matches!(object_type.as_deref(), Some("table") | Some("view")) {
                return Err(refusal(format!(
                    "required schema object {table:?} is neither a table nor a view"
                )));
            }

            let mut stmt = conn.prepare(&format!("PRAGMA table_info(\"{table}\")"))?;
            let columns: std::collections::BTreeSet<String> = stmt
                .query_map([], |row| row.get(1))?
                .collect::<Result<_>>()?;
            for column in *required_columns {
                if !columns.contains(*column) {
                    return Err(refusal(format!(
                        "required column {table}.{column} is missing"
                    )));
                }
            }
        }

        // After the column gate, whose refusal is the more specific one when a
        // view lost a column, and before the first query that reads a view.
        Self::reject_redefined_views(conn)?;

        let identity_count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pending_state WHERE singleton = 1
             AND length(epoch) = 32 AND epoch NOT GLOB '*[^0-9a-f]*'
             AND typeof(revision) = 'integer' AND revision >= 0",
            [],
            |row| row.get(0),
        )?;
        if identity_count != 1 {
            return Err(refusal(
                "pending queue identity is missing or invalid; refusing an unexamined queue",
            ));
        }

        // Indexes, which this gate did not look at until an absent one cost
        // every migrated store a full scan of `file_payloads` per cache miss.
        //
        // A missing index is not a correctness fault, which is exactly why it
        // needs a gate: nothing fails, every answer stays right, and the store
        // silently costs orders of magnitude more to read. That is the shape of
        // defect a test suite is worst at noticing.
        //
        // The expectation is derived from the DDL that creates them
        // (`declared_index_names`), never listed here, so this cannot drift the
        // way `REQUIRED_SCHEMA` would have.
        let present: std::collections::BTreeSet<String> = {
            let mut stmt = conn.prepare(
                "SELECT name FROM sqlite_master WHERE type = 'index' AND name NOT LIKE 'sqlite_%'",
            )?;
            let names = stmt
                .query_map([], |row| row.get(0))?
                .collect::<Result<_>>()?;
            names
        };
        let missing: Vec<String> = declared_index_names()
            .into_iter()
            .filter(|index| !present.contains(index))
            .collect();
        if !missing.is_empty() {
            return Err(missing_declared_indexes_error(missing));
        }
        Ok(())
    }

    /// Refusal text for a store whose schema this binary cannot handle.
    ///
    /// K3: the old messages were `unsupported future schema version 99` and
    /// `unsupported schema version 2` — no store path, no statement of what
    /// this binary supports, and no remedy. An operator with several stores on
    /// disk could not tell which one was refused, and nothing said whether the
    /// fix was to rebuild the kernel or to rebuild the database. Those are
    /// opposite actions and getting them the wrong way round destroys an index.
    ///
    /// The first phrase of the "older binary" remedy is what the Python seam
    /// matches to file the failure under `schema_newer_than_kernel`
    /// (`devmap_engine._FUTURE_SCHEMA_MARKER`, pinned to this source by a
    /// parity test); change it there and here together.
    pub(super) fn unsupported_schema(store: &str, found: i32) -> rusqlite::Error {
        unsupported_schema_error(store, found)
    }

    /// Downcast a store-open error to the stamped/expected schema versions.
    ///
    /// MCP and other shared readers must classify schema-behind by this typed
    /// path, not by matching `"schema"` / `"migrate"` substrings in Display text.
    pub fn unsupported_schema_versions(err: &rusqlite::Error) -> Option<(i32, i32)> {
        match err {
            rusqlite::Error::ToSqlConversionFailure(inner) => inner
                .downcast_ref::<UnsupportedSchema>()
                .map(|typed| (typed.found, typed.expected)),
            _ => None,
        }
    }

    /// Whether `err` is a typed unsupported-schema refusal from this store.
    pub fn is_unsupported_schema(err: &rusqlite::Error) -> bool {
        Self::unsupported_schema_versions(err).is_some()
    }

    /// Downcast a store-open error to the missing declared index names.
    ///
    /// Callers such as `devmap status` and `devmap doctor` classify missing
    /// indexes through this typed path rather than matching substrings of
    /// Display text.
    pub fn missing_declared_indexes(err: &rusqlite::Error) -> Option<&[String]> {
        match err {
            rusqlite::Error::ToSqlConversionFailure(inner) => inner
                .downcast_ref::<MissingDeclaredIndexes>()
                .map(|typed| typed.indexes.as_slice()),
            _ => None,
        }
    }

    /// The schema version stamped on an existing store, without migrating it.
    ///
    /// K3: `Store::open` runs the migration chain under an exclusive
    /// transaction from *every* open, so a read-only command like
    /// `devmap status` silently upgraded the store it was asked to describe.
    /// The probe is the owner peek: immutable when no `-wal` exists, because a
    /// read-only open of a WAL database creates `-wal` and `-shm` beside a
    /// store this command was only asked to describe. A `-wal` that is already
    /// there is opened read-only, so a frame that has not been checkpointed is
    /// still visible, and that open cannot migrate.
    ///
    /// `None` when no store exists at `db_path`. A file that exists but is not
    /// a database is an error, not a `None` — "there is nothing here" and "what
    /// is here is not readable" are different answers.
    pub fn stored_schema_version<P: AsRef<Path>>(db_path: P) -> Result<Option<i32>> {
        let path = db_path.as_ref();
        if !path.is_file() {
            return Ok(None);
        }
        Self::peek_a_still_file(path, || Self::peek_schema_version(path)).map(Some)
    }

    fn peek_schema_version(path: &Path) -> Result<i32> {
        let conn = Self::open_owner_peek(path)?;
        // The same wait every other connection gets. A store locked for a
        // moment — a vacuum, a competing opener — must make `status` and
        // `doctor` wait, not report a failure.
        conn.busy_timeout(Self::BUSY_TIMEOUT)?;
        let version: i32 = match conn.query_row("PRAGMA user_version", [], |row| row.get(0)) {
            Ok(version) => version,
            // A WAL store in a directory this process cannot write: the same
            // shape `Store::open` handles, reached here first because `status`
            // and `doctor` probe the schema before opening.
            Err(error) if Self::directory_refused_the_wal(&error) => {
                let conn = Self::open_immutable(path)?;
                conn.busy_timeout(Self::BUSY_TIMEOUT)?;
                conn.query_row("PRAGMA user_version", [], |row| row.get(0))?
            }
            Err(error) => return Err(error),
        };
        Ok(version)
    }

    /// Whether the migration chain has a path from `version` to
    /// [`CURRENT_SCHEMA_VERSION`].
    ///
    /// The single owner of that question. It was previously implicit in the
    /// shape of [`Self::migrate`] — a version with no `if` arm fell through to
    /// the final equality check — which meant the only way to *ask* was to run
    /// the migration, and running the migration meant having already written to
    /// the file. `Store::open` needs the answer before it writes anything, so
    /// the predicate is stated once and consulted from both places.
    ///
    /// 0 is a store with no schema yet; 1 and 2 are the Python engine's
    /// databases, which this kernel never wrote and cannot read. The numbers in
    /// [`SKIPPED_SCHEMA_VERSIONS`] have no rung.
    pub fn schema_is_migratable(version: i32) -> bool {
        version == 0
            || ((3..=CURRENT_SCHEMA_VERSION).contains(&version)
                && !SKIPPED_SCHEMA_VERSIONS.contains(&version))
    }

    pub(super) fn migrate(conn: &mut Connection, store: &str) -> Result<()> {
        Self::migrate_in_one_transaction(conn, store, false)
    }

    pub(super) fn migrate_tolerating_full_text_damage(
        conn: &mut Connection,
        store: &str,
    ) -> Result<Option<String>> {
        Self::migrate_in_one_transaction(conn, store, true)?;
        // Probe `nodes_fts` after committing the migration transaction: when
        // `nodes_fts_config` is damaged, instantiating the FTS5 virtual table
        // inside an open write transaction causes SQLite's `COMMIT` itself to
        // fail with `SQLITE_CORRUPT` even though no pages were dirtied.
        Ok(Self::validate_schema_naming_index_damage(conn)?.map(|damage| damage.to_string()))
    }

    /// Hold one SQLite writer transaction from the version read through
    /// validation. Per-rung transactions let a slow opener stamp an older
    /// version over a peer's completed upgrade. Failure rolls back the whole
    /// migration; no reader can observe a partially upgraded schema.
    fn migrate_in_one_transaction(
        conn: &mut Connection,
        store: &str,
        tolerate_full_text_damage: bool,
    ) -> Result<()> {
        let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        let upgrades = version != 0 && version != CURRENT_SCHEMA_VERSION;
        let migrated = (|| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            Self::migrate_locked(&tx, store, tolerate_full_text_damage)?;
            tx.commit()
        })();
        if !upgrades {
            return migrated;
        }
        if let Err(error) = migrated {
            // SQLite keeps what a rolled-back transaction wrote to the log
            // until somebody empties it, and the disk may be full because of
            // it. A reader in the way is not worth hiding the failure for.
            let _ = Self::truncate_wal(conn, std::time::Duration::ZERO);
            return Err(error);
        }
        // The upgrade is done. What this leaves, the next builds reclaim.
        if let Err(error) = Self::reclaim_after_an_upgrade(conn) {
            eprintln!("devmap-store: {store} was upgraded, but not made smaller yet: {error}");
        }
        Ok(())
    }

    /// Refuse a store at `version` that the disk has no room to upgrade. Asked
    /// before the connection is configured: a change of journal mode is a write.
    pub(super) fn refuse_an_upgrade_without_room(
        conn: &Connection,
        store: &str,
        version: i32,
    ) -> Result<()> {
        if version == 0 || version == CURRENT_SCHEMA_VERSION {
            return Ok(());
        }
        let Some(dir) = conn
            .path()
            .filter(|path| !path.is_empty())
            .and_then(|path| Path::new(path).parent())
        else {
            return Ok(());
        };
        let size: i64 = conn.query_row(
            "SELECT page_count * page_size FROM pragma_page_count, pragma_page_size",
            [],
            |row| row.get(0),
        )?;
        let need = crate::disk_space::upgrade_needs(size.unsigned_abs());
        let mut free = crate::disk_space::free_bytes(dir);
        if free.is_some_and(|free| free < need) {
            // What a killed upgrade left in the log counts as used until it is
            // emptied. A reader in the way leaves the answer as it was.
            let _ = Self::truncate_wal(conn, std::time::Duration::ZERO);
            free = crate::disk_space::free_bytes(dir);
        }
        match free {
            Some(free) if free < need => Err(rusqlite::Error::ToSqlConversionFailure(Box::new(
                super::NoRoomForUpgrade::new(store, version, need, free),
            ))),
            Some(_) => Ok(()),
            None => {
                eprintln!(
                    "devmap-store: could not tell how much space is free for upgrading {store}; \
                     going on, and a failure would leave the store as it was"
                );
                Ok(())
            }
        }
    }

    /// Hand back the pages the old tables held, a bounded step at a time.
    ///
    /// Inside the upgrade's transaction every moved page went to the log beside
    /// what the upgrade had written, at the moment the disk was fullest. Each
    /// step here is its own transaction, and the log is emptied before the next.
    fn reclaim_after_an_upgrade(conn: &Connection) -> Result<()> {
        let auto_vacuum: i64 = conn.query_row("PRAGMA auto_vacuum", [], |row| row.get(0))?;
        let page_size: i64 = conn.query_row("PRAGMA page_size", [], |row| row.get(0))?;
        let step = Self::incremental_vacuum_max_pages(page_size);
        let mut left = i64::MAX;
        loop {
            let (busy, ..) = Self::truncate_wal(conn, Self::CHECKPOINT_BUSY_TIMEOUT)?;
            let free: i64 = conn.query_row("PRAGMA freelist_count", [], |row| row.get(0))?;
            // Only an INCREMENTAL store can hand pages back this way, with a
            // reader on the log each step would only make it longer, and a step
            // that freed nothing would be repeated for ever.
            if busy != 0 || auto_vacuum != 2 || free == 0 || free >= left {
                return Ok(());
            }
            left = free;
            Self::release_free_pages(conn, free.min(step))?;
        }
    }

    fn migrate_locked(
        conn: &Connection,
        store: &str,
        tolerate_full_text_damage: bool,
    ) -> Result<Option<String>> {
        let version: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if !Self::schema_is_migratable(version) {
            return Err(Self::unsupported_schema(store, version));
        }
        let mut version = version;
        if version == 0 {
            let tx = conn;
            tx.execute_batch(CREATE_SCHEMA_V3)?;
            tx.execute_batch(BUILD_HISTORY_TABLE)?;
            // Probed rather than unconditional, for the same reason the
            // v6→v7 step probes: `ADD COLUMN` is not idempotent, so a
            // partially-created store must not make this fatal.
            if !Self::has_column(tx, "generations", "repo_root")? {
                tx.execute_batch(MIGRATION_V6_TO_V7)?;
            }
            // A fresh database stamps CURRENT_SCHEMA_VERSION directly and
            // never runs the migration chain, so every table added by a
            // later migration must also be created here.
            //
            // `VALIDITY_RANGE_TABLES` stands where `UNRESOLVED_TABLE` used
            // to: since v18 the unresolved ledger *is* a view over
            // `unresolved_rows`, and applying the v9 batch here would try to
            // index that view. `UNRESOLVED_TABLE` remains the v8→v9 rung for
            // stores old enough to need it.
            tx.execute_batch(VALIDITY_RANGE_TABLES)?;
            tx.execute_batch(COVERAGE_GAPS_TABLE)?;
            tx.execute_batch(MIGRATION_V18_TO_V19)?;
            tx.execute_batch(MIGRATION_V19_TO_V20)?;
            // A fresh store never creates the two indexes v21 drops, so this is
            // a no-op here. Applied anyway, because the fresh path and the
            // ladder must land on the same schema: the one thing this batch
            // list exists to guarantee is that a store built from scratch and a
            // store migrated up are indistinguishable, and a rung skipped here
            // "because it cannot matter" is how that stops being true.
            tx.execute_batch(MIGRATION_V20_TO_V21)?;
            // Applied on the fresh path too, over the empty v18 shape
            // `VALIDITY_RANGE_TABLES` just created. Its backfill copies nothing
            // and its `DROP TABLE`/`RENAME` land the same columns a migrated
            // store gets, which is the property `FRESH_SCHEMA_BATCHES` exists
            // to hold: a store built from scratch and one walked up the ladder
            // are indistinguishable.
            tx.execute_batch(MIGRATION_V21_TO_V22)?;
            // After v21's drop of the same index, as on the ladder.
            tx.execute_batch(MIGRATION_V23_TO_V24)?;
            tx.execute_batch(MIGRATION_V25_TO_V26)?;
            Self::add_dead_evidence_columns(tx)?;
            // Over the empty v27 shape just built, like the v22 rung above:
            // the fresh path and the ladder land on one schema because they run
            // one batch.
            Self::migrate_to_v28(tx)?;
            Self::migrate_to_v29(tx)?;
            Self::migrate_to_v30(tx)?;
            Self::migrate_to_v31(tx)?;
            Self::migrate_to_v32(tx)?;
            Self::migrate_to_v33(tx)?;
            Self::migrate_to_v34(tx)?;
            Self::migrate_to_v35(tx)?;
            Self::migrate_to_v36(tx)?;
            Self::migrate_to_v37(tx)?;
            Self::migrate_to_v38(tx)?;
            Self::migrate_to_v39(tx)?;
            Self::migrate_to_v40(tx)?;
            Self::migrate_to_v41(tx)?;
            Self::migrate_to_v42(tx)?;
            Self::migrate_to_v43(tx)?;
            Self::migrate_to_v44(tx)?;
            Self::migrate_to_v45(tx)?;
            Self::migrate_to_v47(tx)?;
            Self::migrate_to_v48(tx)?;
            // v28 drops the six flat tables the batches above just made
            // empty, which on a store with no content yet leaves their pages
            // on the freelist: a brand-new file that already reads as "worth
            // reclaiming" to `vacuum_if_needed`. Nothing is referenced by
            // them, so give the pages back before the file is first used.
            Self::release_free_pages(tx, 0)?;
            Self::stamp_new(tx)?;
            Self::stamp_reader_compat(tx)?;
            Self::heal_seed_rebind_table(tx)?;
            Self::heal_additive_metadata_tables(tx)?;
            Self::validate_schema(tx)?;
            tx.execute(
                &format!("PRAGMA user_version = {}", CURRENT_SCHEMA_VERSION),
                [],
            )?;
            return Ok(None);
        }
        if version == 3 {
            let tx = conn;
            tx.execute_batch(CREATE_SCHEMA_V3)?;
            tx.execute_batch(MIGRATION_V3_TO_V4)?;
            tx.execute("PRAGMA user_version = 4", [])?;
            version = 4;
        }
        if version == 4 {
            let tx = conn;
            tx.execute_batch(CREATE_SCHEMA_V3)?;
            tx.execute_batch(MIGRATION_V4_TO_V5)?;
            // v5's two edge indexes name `generation_edges`, which v18 turned
            // into a view — and `CREATE INDEX` on a view is an error, not a
            // no-op. Same probe, same reason, as the v12→v13 step below: this
            // rung meets whatever `CREATE_SCHEMA_V3` above left, and on a store
            // that already carries the current shape that is a view.
            if Self::relation_is_table(tx, "generation_edges")? {
                tx.execute_batch(MIGRATION_V4_TO_V5_EDGE_INDEXES)?;
            }
            let has_analysis_json = {
                let mut stmt = tx.prepare("PRAGMA table_info(generations)")?;
                let columns = stmt.query_map([], |row| row.get::<_, String>(1))?;
                let mut found = false;
                for column in columns {
                    if column? == "analysis_json" {
                        found = true;
                        break;
                    }
                }
                found
            };
            if !has_analysis_json {
                tx.execute(
                    "ALTER TABLE generations ADD COLUMN analysis_json TEXT NOT NULL
                     DEFAULT '{\"total_files\":0,\"total_symbols\":0,\"total_edges\":0,\"dead_symbols\":[],\"communities\":[],\"status\":\"Ok\"}'",
                    [],
                )?;
            }
            // Stamp exactly 5, never `CURRENT_SCHEMA_VERSION`. Stamping the
            // moving target would mark this database as carrying every later
            // migration's tables while creating none of them.
            tx.execute("PRAGMA user_version = 5", [])?;
            version = 5;
        }
        if version == 5 {
            let tx = conn;
            tx.execute_batch(MIGRATION_V5_TO_V6)?;
            tx.execute("PRAGMA user_version = 6", [])?;
            // No validation mid-chain: `validate_schema` asserts the *current*
            // schema, which a v6 database legitimately does not satisfy yet.
            // The end-of-migration check below is the authoritative gate.
            version = 6;
        }
        if version == 6 {
            let tx = conn;
            // `ADD COLUMN` is not idempotent, and a database can reach this step
            // already carrying the column (a re-stamped user_version, or a fresh
            // create that applied the current schema before migrating). Probe
            // first so re-running the step is safe rather than fatal.
            if !Self::has_column(tx, "generations", "repo_root")? {
                tx.execute_batch(MIGRATION_V6_TO_V7)?;
            }
            tx.execute("PRAGMA user_version = 7", [])?;
            // No mid-chain validation: `validate_schema` asserts the *current*
            // schema, which a v7 database legitimately does not satisfy yet.
            version = 7;
        }
        if version == 7 {
            let tx = conn;
            // Same idempotency probe as v7: `ADD COLUMN` is not repeatable, and
            // a database can arrive here already carrying the columns from a
            // fresh create that applied the current schema before migrating.
            if !Self::has_column(tx, "generation_files", "grammar_version")? {
                tx.execute_batch(MIGRATION_V7_TO_V8)?;
            }
            tx.execute("PRAGMA user_version = 8", [])?;
            // No mid-chain validation, for the same reason as v7 above:
            // `validate_schema` asserts the *current* schema, and a v8 database
            // legitimately does not satisfy it until v9 adds
            // `generation_unresolved`. The final validation below covers it.
            version = 8;
        }
        if version == 8 {
            let tx = conn;
            // `CREATE TABLE IF NOT EXISTS` is idempotent, so this needs no
            // probe — but the two indexes beside it are not: since v18
            // `generation_unresolved` may already be a view, and indexing one
            // is an error. Skipped whole rather than split, because the table
            // and its indexes are one shape: if the relation is not a table,
            // none of this batch applies.
            if !Self::relation_exists(tx, "generation_unresolved")? {
                tx.execute_batch(MIGRATION_V8_TO_V9)?;
            }
            tx.execute("PRAGMA user_version = 9", [])?;
            // No mid-chain validation: `validate_schema` asserts the *current*
            // schema, and a v9 database legitimately lacks the v10
            // `classification` column until the next step adds it.
            version = 9;
        }
        if version == 9 {
            let tx = conn;
            // Same idempotency probe as v7/v8: `ADD COLUMN` is not repeatable,
            // and a fresh create applies the current `UNRESOLVED_TABLE`, which
            // already carries the column, before this chain runs.
            //
            // The `relation_is_table` half is v18's: the batch both adds a
            // column and creates an index, and neither is legal against the
            // view `generation_unresolved` became.
            if Self::relation_is_table(tx, "generation_unresolved")?
                && !Self::has_column(tx, "generation_unresolved", "classification")?
            {
                tx.execute_batch(MIGRATION_V9_TO_V10)?;
            }
            tx.execute("PRAGMA user_version = 10", [])?;
            // No mid-chain validation: a v10 database legitimately lacks the
            // v11 `receiver` column until the next step adds it.
            version = 10;
        }
        if version == 10 {
            let tx = conn;
            if Self::relation_is_table(tx, "generation_unresolved")?
                && !Self::has_column(tx, "generation_unresolved", "receiver")?
            {
                tx.execute_batch(MIGRATION_V10_TO_V11)?;
            }
            tx.execute("PRAGMA user_version = 11", [])?;
            // No mid-chain validation: a v11 database legitimately lacks the
            // v12 body-signature columns until the next step adds them.
            version = 11;
        }
        if version == 11 {
            let tx = conn;
            if !Self::has_column(tx, "generation_nodes", "body_exact")? {
                tx.execute_batch(MIGRATION_V11_TO_V12)?;
            }
            tx.execute("PRAGMA user_version = 12", [])?;
            // No mid-chain validation: v13 adds the extraction-cache index
            // below, and the end-of-chain check is the authoritative one.
            version = 12;
        }
        if version == 12 {
            let tx = conn;
            // `CREATE INDEX IF NOT EXISTS` is idempotent, but it is not legal
            // on a view, and `generation_files` became one in v17. A fresh
            // store applies `CREATE_SCHEMA_V3` — which carries the current
            // shape, as every later migration's probe assumes — and then walks
            // this chain, so this step *does* meet a view and must ask first.
            // The index it creates has a successor there:
            // `idx_file_payloads_identity`, on the same four columns, over one
            // row per distinct payload instead of one per generation and file.
            if Self::relation_is_table(tx, "generation_files")? {
                tx.execute_batch(MIGRATION_V12_TO_V13)?;
            }
            tx.execute("PRAGMA user_version = 13", [])?;
            // No mid-chain validation: v14 adds the coverage-gap inventory and
            // the edge resolution column below, and the end-of-chain check is
            // the authoritative one.
            version = 13;
        }
        if version == 13 {
            let tx = conn;
            // `CREATE TABLE IF NOT EXISTS` is idempotent, so this needs no
            // probe — unlike the ADD COLUMN migrations above.
            tx.execute_batch(COVERAGE_GAPS_TABLE)?;
            tx.execute("PRAGMA user_version = 14", [])?;
            // No mid-chain validation: v15 adds the edge resolution column
            // below, and the end-of-chain check is the authoritative one.
            version = 14;
        }
        if version == 14 {
            let tx = conn;
            // Same idempotency probe as v7/v8/v10/v11: `ADD COLUMN` is not
            // repeatable, and a fresh create applies `CREATE_SCHEMA_V3`, which
            // already carries the column, before this chain runs.
            // The `relation_is_table` half is v18's: `ALTER TABLE ... ADD
            // COLUMN` cannot name the view `generation_edges` became.
            if Self::relation_is_table(tx, "generation_edges")?
                && !Self::has_column(tx, "generation_edges", "resolution")?
            {
                tx.execute_batch(MIGRATION_V14_TO_V15)?;
            }
            tx.execute("PRAGMA user_version = 15", [])?;
            // No mid-chain validation, for the same reason as every step above:
            // `validate_schema` asserts the *current* schema, and a v15 database
            // legitimately lacks `generation_edges.candidate_total` until v16
            // adds it and the `file_payloads` split until v17. The call that
            // stood here made `Store::open` fail outright — "required column
            // generation_edges.candidate_total is missing" — for every store
            // stamped 5 through 14, which is every installation that had not
            // already been migrated. The end-of-chain check below is the
            // authoritative gate, and `migration_ladder.rs` walks every rung.
            version = 15;
        }
        if version == 15 {
            let tx = conn;
            // Same idempotency probe as v7/v8/v10/v11/v14.
            if Self::relation_is_table(tx, "generation_edges")?
                && !Self::has_column(tx, "generation_edges", "candidate_total")?
            {
                tx.execute_batch(MIGRATION_V15_TO_V16)?;
            }
            tx.execute("PRAGMA user_version = 16", [])?;
            // No mid-chain validation: a v16 database legitimately predates the
            // v17 payload split. It happened to satisfy `validate_schema`
            // because `REQUIRED_SCHEMA` names no v17-only column — which is an
            // accident of that list, not a property of the schema, and is
            // exactly the kind of accident the rule exists to stop relying on.
            version = 16;
        }
        if version == 16 {
            let tx = conn;
            // Not an `ADD COLUMN`, so the idempotency probe is different: the
            // step is complete exactly when `generation_files` has become a
            // view. A fresh create applies `CREATE_SCHEMA_V3`, which already
            // carries the split, before this chain runs.
            let already_split: bool = tx
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master
                      WHERE name = 'generation_files' AND type = 'view'",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .map(|count| count > 0)?;
            if !already_split {
                tx.execute_batch(MIGRATION_V16_TO_V17)?;
            }
            tx.execute("PRAGMA user_version = 17", [])?;
            // No mid-chain validation: `validate_schema` asserts the *current*
            // schema, and a v17 database legitimately has `generation_edges` as
            // a table and no `edge_rows` until the step below runs.
            version = 17;
        }
        if version == 17 {
            let tx = conn;
            // Each relation is asked about separately, and "is it still a
            // base table?" is the whole question: absent means there is
            // nothing to carry, a view means this rung already ran, and only a
            // table has rows that need moving onto ranges.
            //
            // A single probe over `generation_edges` was the first shape of
            // this step and it was wrong for a store that has one relation and
            // not the other — a hand-built v3 fixture picks up
            // `generation_unresolved` at rung 9 and never acquires a
            // `generation_edges` at all, and the single probe read that as
            // "already migrated" and left the store with no edge relation.
            let carry_edges = Self::relation_is_table(tx, "generation_edges")?;
            let carry_unresolved = Self::relation_is_table(tx, "generation_unresolved")?;
            if carry_edges {
                tx.execute_batch(MIGRATION_V17_TO_V18_RENAME_EDGES)?;
            }
            if carry_unresolved {
                tx.execute_batch(MIGRATION_V17_TO_V18_RENAME_UNRESOLVED)?;
            }
            // Unconditional, and idempotent by `IF NOT EXISTS`: the v18 shape
            // must exist at the end of this rung however the store arrived.
            Self::index_row_tables(tx, VALIDITY_RANGE_TABLES)?;
            if carry_edges {
                tx.execute_batch(MIGRATION_V17_TO_V18_BACKFILL_EDGES)?;
            }
            if carry_unresolved {
                tx.execute_batch(MIGRATION_V17_TO_V18_BACKFILL_UNRESOLVED)?;
            }
            tx.execute("PRAGMA user_version = 18", [])?;
            // No mid-chain validation: `validate_schema` asserts the *current*
            // schema, and a v18 database legitimately has no
            // `generation_file_digests` until the step below runs.
            version = 18;
        }
        if version == 18 {
            let tx = conn;
            // Purely additive, and idempotent by `IF NOT EXISTS`. There is no
            // backfill and there deliberately cannot be one: a digest is a
            // function of the resolver's output for a file, and SQL cannot
            // re-derive that from the stored rows without deciding, per file,
            // which of them the *next* build would still want — which is the
            // question the write path answers and this table only caches. An
            // absent digest reads as "unknown" and makes the next build compare
            // that file's rows exactly as v18 did, so the empty table is a
            // correct starting state rather than a gap to be filled.
            tx.execute_batch(MIGRATION_V18_TO_V19)?;
            tx.execute("PRAGMA user_version = 19", [])?;
            version = 19;
        }
        if version == 19 {
            if !Self::has_column(conn, "generations", "repo_root")? {
                return Err(refusal("required column generations.repo_root is missing"));
            }
            if !Self::has_column(conn, "pending_paths", "revision")? {
                conn.execute_batch(MIGRATION_V19_TO_V20)?;
            } else if !Self::relation_is_table(conn, "pending_state")? {
                return Err(refusal(
                    "pending revisions exist without their durable store identity",
                ));
            }
            // A re-entered migration must preserve an already established epoch
            // and counter, including claims held by another process.
            conn.execute("PRAGMA user_version = 20", [])?;
            // 20, not `CURRENT_SCHEMA_VERSION`. This rung leaves the store at
            // exactly the version it just stamped, and the next `if` decides
            // what follows; assigning the constant here would have made every
            // future rung unreachable for a store arriving at v19, which is the
            // silent kind of migration bug — the store reports current and is
            // missing the work.
            version = 20;
        }
        if version == 20 {
            // Idempotent (`DROP INDEX IF EXISTS`) and outside a transaction of
            // its own for the same reason the rungs above are: `run_migrations`
            // is already called inside one.
            conn.execute_batch(MIGRATION_V20_TO_V21)?;
            conn.execute("PRAGMA user_version = 21", [])?;
            version = 21;
        }
        if version == 21 {
            // The ledger's three interned columns. Unlike every rung above it
            // this one *moves rows*, so it counts them.
            //
            // The backfill is three joins — path, reason text, classification
            // text — and a join drops the rows it cannot match rather than
            // failing. Every value was inserted into its pool one statement
            // earlier so none can miss, but "cannot miss" is an argument and a
            // silently shorter ledger is the failure it would be making: the
            // store would open clean, and the missing rows would read as calls
            // that resolved. Counted before and after, and refused loudly on
            // any difference, inside the same transaction that did the move.
            // Guarded on the shape, not on the stamp, the way the v19 rung is.
            //
            // A rung reached with its work already done is not hypothetical
            // here: two processes opening one mid-chain store race through this
            // ladder, and the loser arrives with `version` read before the
            // winner committed. This batch reads `unresolved_rows.reason`, a
            // column the winner has just removed, so unguarded it fails the
            // whole open with `no such column: reason` — which is exactly what
            // `concurrent_openers_of_a_mid_chain_store_converge_on_one_schema`
            // and `the_extraction_cache_fallback_uses_an_index_rather_than_
            // scanning` caught, the latter by re-stamping a current store to
            // v12 and walking it up.
            //
            // The stamp still advances in both arms. A store that already has
            // the interned shape *is* a v22 store; refusing to say so would
            // leave it walking this rung on every open forever.
            if Self::has_column(conn, "unresolved_rows", "reason")? {
                let before: i64 =
                    conn.query_row("SELECT COUNT(*) FROM unresolved_rows", [], |row| row.get(0))?;
                conn.execute_batch(MIGRATION_V21_TO_V22)?;
                let after: i64 =
                    conn.query_row("SELECT COUNT(*) FROM unresolved_rows", [], |row| row.get(0))?;
                if before != after {
                    return Err(refusal(format!(
                        "interning the unresolved-call ledger lost rows: {before} before, \
                         {after} after; the store has been left unmigrated"
                    )));
                }
            }
            conn.execute("PRAGMA user_version = 22", [])?;
            version = 22;
        }
        if version == 22 {
            // Version-only rung: LanguageServer / LanguageServerDispatch kinds
            // are free TEXT on the existing resolution column. Advancing the
            // stamp makes an older binary refuse the store rather than
            // reconstructing those rows as neighbouring tiers.
            conn.execute("PRAGMA user_version = 23", [])?;
            version = 23;
        }
        if version == 23 {
            // `CREATE INDEX IF NOT EXISTS`, so a racing opener that already
            // built it makes this a no-op rather than a failure.
            Self::index_row_tables(conn, MIGRATION_V23_TO_V24)?;
            conn.execute("PRAGMA user_version = 24", [])?;
            version = 24;
        }
        if version == 24 {
            // Version-only rung: `Registers` edges (route middleware) are free
            // TEXT in the existing `edge_kind` column. Advancing the stamp
            // makes an older binary refuse the store at open instead of
            // failing every edge read on a kind it cannot parse.
            conn.execute("PRAGMA user_version = 25", [])?;
            version = 25;
        }
        if version == 25 {
            // Not over a view: a store re-stamped to an earlier version and
            // walked up carries v28's `generation_literals` view, and indexing
            // a view is an error. The table is absent (a real v25 store) or the
            // rung's own.
            if Self::relation_is_table(conn, "generation_literals")?
                || !Self::relation_exists(conn, "generation_literals")?
            {
                conn.execute_batch(MIGRATION_V25_TO_V26)?;
            }
            conn.execute("PRAGMA user_version = 26", [])?;
            version = 26;
        }
        if version == 26 {
            Self::add_dead_evidence_columns(conn)?;
            conn.execute("PRAGMA user_version = 27", [])?;
            version = 27;
        }
        if version == 27 {
            Self::migrate_to_v28(conn)?;
            conn.execute("PRAGMA user_version = 28", [])?;
            version = 28;
        }
        if version == 28 {
            Self::migrate_to_v29(conn)?;
            conn.execute("PRAGMA user_version = 29", [])?;
            version = 29;
        }
        if version == 29 {
            Self::migrate_to_v30(conn)?;
            conn.execute("PRAGMA user_version = 30", [])?;
            version = 30;
        }
        if version == 30 {
            Self::migrate_to_v31(conn)?;
            conn.execute("PRAGMA user_version = 31", [])?;
            version = 31;
        }
        if version == 31 {
            Self::migrate_to_v32(conn)?;
            conn.execute("PRAGMA user_version = 32", [])?;
            version = 32;
        }
        if version == 32 {
            Self::migrate_to_v33(conn)?;
            conn.execute("PRAGMA user_version = 33", [])?;
            version = 33;
        }
        if version == 33 {
            Self::migrate_to_v34(conn)?;
            conn.execute("PRAGMA user_version = 34", [])?;
            version = 34;
        }
        if version == 34 {
            Self::migrate_to_v35(conn)?;
            conn.execute("PRAGMA user_version = 35", [])?;
            version = 35;
        }
        if version == 35 {
            Self::migrate_to_v36(conn)?;
            conn.execute("PRAGMA user_version = 36", [])?;
            version = 36;
        }
        if version == 36 {
            Self::migrate_to_v37(conn)?;
            conn.execute("PRAGMA user_version = 37", [])?;
            version = 37;
        }
        if version == 37 {
            Self::migrate_to_v38(conn)?;
            conn.execute("PRAGMA user_version = 38", [])?;
            version = 38;
        }
        if version == 38 {
            Self::migrate_to_v39(conn)?;
            conn.execute("PRAGMA user_version = 39", [])?;
            version = 39;
        }
        if version == 39 {
            Self::migrate_to_v40(conn)?;
            conn.execute("PRAGMA user_version = 40", [])?;
            version = 40;
        }
        if version == 40 {
            Self::migrate_to_v41(conn)?;
            conn.execute("PRAGMA user_version = 41", [])?;
            version = 41;
        }
        if version == 41 {
            Self::migrate_to_v42(conn)?;
            conn.execute("PRAGMA user_version = 42", [])?;
            version = 42;
        }
        if version == 42 {
            Self::migrate_to_v43(conn)?;
            conn.execute("PRAGMA user_version = 43", [])?;
            version = 43;
        }
        if version == 43 {
            Self::migrate_to_v44(conn)?;
            conn.execute("PRAGMA user_version = 44", [])?;
            version = 44;
        }
        if version == 44 {
            Self::migrate_to_v45(conn)?;
            conn.execute("PRAGMA user_version = 45", [])?;
            version = 45;
        }
        // No rung makes or leaves a 46: see `SKIPPED_SCHEMA_VERSIONS`.
        if version == 45 {
            Self::migrate_to_v47(conn)?;
            conn.execute("PRAGMA user_version = 47", [])?;
            version = 47;
        }
        if version == 47 {
            Self::migrate_to_v48(conn)?;
            conn.execute("PRAGMA user_version = 48", [])?;
            version = 48;
        }
        if version != CURRENT_SCHEMA_VERSION {
            return Err(Self::unsupported_schema(store, version));
        }
        // A store already at the current version can still be missing what a
        // later build of the same version added to the fresh schema.
        Self::heal_payload_digest(conn)?;
        Self::heal_seed_rebind_table(conn)?;
        Self::heal_additive_metadata_tables(conn)?;
        // Whatever a same-version writer left unconverted stays so, and the
        // readers refuse it by name; only the migration refuses the store. The
        // list is not dropped: `Store::status` asks the same question of the
        // store (`payload_encoding_reason_locked`) and names the paths in
        // `degraded_reason`, so an open that could not convert is visible.
        Self::heal_extraction_encoding(conn)?;
        Self::heal_declared_indexes(conn)?;
        Self::stamp_reader_compat(conn)?;
        if tolerate_full_text_damage {
            Self::validate_schema_without_full_text(conn)?;
            Ok(None)
        } else {
            Self::validate_schema(conn)?;
            Ok(None)
        }
    }
}

fn collapse_whitespace(sql: &str) -> String {
    sql.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The views a fresh store defines, `(name, sql)`, as SQLite stores their text.
///
/// Every open compares the store's views to these, so this runs once in every
/// process that opens one. Only the statements that define a view are run, in
/// an empty in-memory database: SQLite does not resolve the tables a view names
/// until it is read, and running the whole schema to get the same few rows was
/// nine tenths of an open. `declared_views_are_the_ones_a_whole_schema_defines`
/// compares the two.
fn declared_views() -> &'static [(String, String)] {
    static VIEWS: std::sync::OnceLock<Vec<(String, String)>> = std::sync::OnceLock::new();
    VIEWS.get_or_init(|| {
        views_defined_by(
            crate::schema::FRESH_SCHEMA_BATCHES
                .iter()
                .flat_map(|batch| view_statements(batch)),
        )
    })
}

/// The `CREATE VIEW` and `DROP VIEW` statements of a schema batch, in order. No
/// view in the schema holds a `;` or an unbalanced quote in its text; the test
/// that compares the result to the whole schema's would say so.
fn view_statements(batch: &str) -> impl Iterator<Item = &str> {
    batch
        .match_indices("CREATE VIEW ")
        .chain(batch.match_indices("DROP VIEW "))
        .map(|(at, _)| at)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .filter_map(|at| batch[at..].find(';').map(|end| &batch[at..=at + end]))
}

/// Run `batches` in a throwaway in-memory database and list the views it holds.
fn views_defined_by<'a>(batches: impl IntoIterator<Item = &'a str>) -> Vec<(String, String)> {
    let conn = Connection::open_in_memory().expect("an in-memory database opens");
    for batch in batches {
        conn.execute_batch(batch)
            .expect("the schema's own batches run on an empty database");
    }
    let mut stmt = conn
        .prepare("SELECT name, sql FROM sqlite_schema WHERE type = 'view' ORDER BY name")
        .expect("sqlite_schema is readable");
    let rows = stmt
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("sqlite_schema is readable")
        .collect::<std::result::Result<Vec<_>, _>>()
        .expect("sqlite_schema rows decode");
    rows
}

#[cfg(test)]
mod declared_view_tests {
    #[test]
    fn declared_views_are_the_ones_a_whole_schema_defines() {
        let whole = super::views_defined_by(crate::schema::FRESH_SCHEMA_BATCHES.iter().copied());
        assert!(!whole.is_empty(), "the schema defines views");
        assert_eq!(super::declared_views(), whole);
    }
}
