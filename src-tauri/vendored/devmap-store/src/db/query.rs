use super::{
    append_kinds, append_languages, append_narrowing, append_paths, checked_min_confidence,
    checked_span, decode_stored_outcome, distinct_kinds, fts_match_query, literal_predicate,
    lock_conn, refusal, sqlite_limit, stored_symbol_from_row, AskFtsCandidate, AskFtsOptions,
    AskFtsPage, CallersPage, DeadFilter, DeadPage, EdgeSide, FileEdges, GenerationKindStats,
    IndexedFiles, Keyed, KeywordNarrowing, LiteralPage, PathRanks, PrecomputedIntelMeta,
    SearchNarrowing, SearchPage, Store, StoredEdge, StoredFile, StoredLiteral, StoredSymbol,
    StoredSymbolDefinition, ASK_BODY_FTS_ORD_SQL, ASK_BODY_FTS_PAYLOAD_SQL, ASK_FTS_ORD_SQL,
    ASK_FTS_PAYLOAD_SQL, FILE_PAYLOAD_IN, FTS_ORD_SQL, FTS_PAYLOAD_SQL, LITERAL_SITES,
};
use crate::edge_index::{EdgeOrder, GenerationEdges, GenerationEdgesBuilder};
use devmap_analyze::bloat::SymbolSizeRecord;
use devmap_analyze::clones::CloneCandidate;
use devmap_analyze::model::{
    AnalysisDisclosure, DeadEvidence, DeadSymbolReport, ExcludedPopulation,
};
use devmap_analyze::{DeadClusterScan, FileCouplingRecord, GodNode, ImportCycle, UnwiredScan};
use devmap_extract::model::{confidence_millis, Extraction, SymbolKind};
use rusqlite::types::ToSql;
use rusqlite::OptionalExtension;
use rusqlite::{params, params_from_iter, Connection, Result};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// An analysis document's own text with `dead_symbols` and `communities` cut
/// out, from its first and last bytes and the text its `status` was written as.
/// `None` unless both cuts are proven; see [`Store::analysis_excerpt_in`].
pub(super) fn analysis_excerpt(status_json: &str, head: &[u8], tail: &[u8]) -> Option<String> {
    let find = |haystack: &[u8], needle: &[u8]| {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    };
    // Up to and including the comma before the first array.
    let cut = find(head, b"\"dead_symbols\":[")?;
    let head = std::str::from_utf8(&head[..cut]).ok()?;
    if !head.starts_with('{') || head[1..].contains(['{', '[', '\\']) || !head.ends_with(',') {
        return None;
    }
    let status = format!(",\"status\":{status_json},");
    let from = find(tail, status.as_bytes())? + 1;
    let tail = std::str::from_utf8(&tail[from..]).ok()?;
    let excerpt = format!("{head}{tail}");
    serde_json::from_str::<serde::de::IgnoredAny>(&excerpt).ok()?;
    Some(excerpt)
}

impl Store {
    pub fn search_fts(&self, query: &str, limit: usize) -> Result<Vec<(String, String, String)>> {
        if query.trim().is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let conn = lock_conn(&self.conn)?;
        let (snapshot, gen) = match Self::latest_snapshot(&conn)? {
            Some(pinned) => pinned,
            None => return Ok(vec![]),
        };
        let read = || -> Result<Vec<(String, String, String)>> {
            let mut stmt = snapshot.prepare(&format!(
                "SELECT name, qualified_name, path
                     FROM nodes_fts
                     WHERE {FTS_PAYLOAD_SQL} IN (
                               SELECT r.payload_id
                                 FROM generations g
                                 JOIN file_rows r
                                   ON g.id >= r.valid_from
                                  AND (r.valid_to IS NULL OR g.id < r.valid_to)
                                WHERE g.id = ?1)
                       AND nodes_fts MATCH ?2
                     ORDER BY rowid
                     LIMIT ?3"
            ))?;
            let match_q = fts_match_query(query)?;
            let rows = stmt.query_map(params![gen, match_q, sqlite_limit(limit)], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?;
            let mut out = Vec::new();
            for r in rows {
                out.push(r?);
            }
            if out.is_empty() {
                Self::require_searchable_index(&snapshot, gen)?;
            }
            Ok(out)
        };
        read().map_err(|error| Self::fts_verdict(&snapshot, error))
    }

    /// Search only the latest persisted generation. This never reads or parses
    /// the source tree, so callers cannot accidentally turn a query into a build.
    /// Every symbol row in the latest generation.
    ///
    /// Semantic ranking scores the whole corpus, not a keyword-matched page:
    /// the point of it is to find symbols whose *names do not contain the query
    /// terms*, which is exactly what `search_symbols` cannot return. A
    /// primary-key range scan over one generation is the cheapest way to get
    /// them, and there is nothing to precompute or keep in step.
    pub fn all_symbols(&self) -> Result<Vec<StoredSymbol>> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(Vec::new());
        };
        Self::all_symbols_in(&snapshot, gen)
    }

    /// [`Self::all_symbols`] of a generation the caller already holds. `None`
    /// when the store no longer does.
    pub fn all_symbols_in_generation(&self, generation: u32) -> Result<Option<Vec<StoredSymbol>>> {
        let conn = lock_conn(&self.conn)?;
        let Some(snapshot) = Self::generation_snapshot(&conn, generation)? else {
            return Ok(None);
        };
        Self::all_symbols_in(&snapshot, generation).map(Some)
    }

    /// Semantic ranking needs all symbols, qualified by the same snapshot's
    /// source root and analysis. No lock is held while the caller ranks them.
    pub fn all_symbols_page(&self) -> Result<Option<SearchPage>> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, generation)) = Self::latest_snapshot_paused(&conn)? else {
            return Ok(None);
        };
        let rows = Self::all_symbols_in(&snapshot, generation)?;
        Ok(Some(SearchPage {
            generation,
            total: u32::try_from(rows.len()).map_err(|_| refusal("symbol count exceeds u32"))?,
            rows,
            repo_root: self.generation_repo_root_in(&snapshot, generation)?,
            analysis: self.analysis_disclosure_in(&snapshot, generation)?,
            narrowing: None,
        }))
    }

    /// [`Self::all_symbols_page`], with every file the same generation indexed
    /// as `(path, language)`, ordered by path.
    ///
    /// A scoped ranking checks its path prefixes and languages against this
    /// list, so it has to describe the generation the rows came from: a list
    /// read by a second "latest" lookup could refuse a prefix the rows do
    /// cover, or admit one they do not. Read from the generation's files, not
    /// derived from the rows, so a file is listed whatever it declares.
    pub fn all_symbols_page_with_files(&self) -> Result<Option<(SearchPage, IndexedFiles)>> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, generation)) = Self::latest_snapshot_paused(&conn)? else {
            return Ok(None);
        };
        let rows = Self::all_symbols_in(&snapshot, generation)?;
        let mut stmt = snapshot.prepare(
            "SELECT p.path, f.language
             FROM generation_files f
             JOIN paths p ON p.id = f.file_id
             WHERE f.generation_id = ?1
             ORDER BY p.path",
        )?;
        let files = stmt
            .query_map(params![generation], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<(String, String)>>>()?;
        Ok(Some((
            SearchPage {
                generation,
                total: u32::try_from(rows.len())
                    .map_err(|_| refusal("symbol count exceeds u32"))?,
                rows,
                repo_root: self.generation_repo_root_in(&snapshot, generation)?,
                analysis: self.analysis_disclosure_in(&snapshot, generation)?,
                narrowing: None,
            },
            files,
        )))
    }

    /// Lightweight metadata for the latest generation: generation ID, `repo_root`,
    /// and sorted `(path, language)` list without loading any symbol rows.
    pub fn latest_generation_files_and_root(
        &self,
    ) -> Result<Option<(u32, Option<String>, IndexedFiles)>> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, generation)) = Self::latest_snapshot_paused(&conn)? else {
            return Ok(None);
        };
        let mut stmt = snapshot.prepare(
            "SELECT p.path, f.language
             FROM generation_files f
             JOIN paths p ON p.id = f.file_id
             WHERE f.generation_id = ?1
             ORDER BY p.path",
        )?;
        let files = stmt
            .query_map(params![generation], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<(String, String)>>>()?;
        let repo_root = self.generation_repo_root_in(&snapshot, generation)?;
        Ok(Some((generation, repo_root, files)))
    }

    /// Symbols in `generation` whose exact `name` is in `names`, ordered by
    /// `(file_rows.row_id, payload_nodes.ord_in_file)` to match
    /// [`Self::all_symbols_page_with_files`].
    ///
    /// Uses `idx_payload_nodes_name` on v40+ stores; falls back to scanning the
    /// generation once on older read-only stores that lack that index.
    pub fn symbols_by_names_in_generation(
        &self,
        generation: u32,
        names: &[&str],
    ) -> Result<Vec<StoredSymbol>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let mut unique: Vec<&str> = names.iter().copied().filter(|n| !n.is_empty()).collect();
        unique.sort_unstable();
        unique.dedup();
        if unique.is_empty() {
            return Ok(Vec::new());
        }

        let conn = lock_conn(&self.conn)?;
        let has_name_index: bool = conn.query_row(
            "SELECT EXISTS(
                 SELECT 1 FROM sqlite_master
                  WHERE type = 'index' AND name = 'idx_payload_nodes_name'
             )",
            [],
            |row| row.get(0),
        )?;
        if !has_name_index {
            let wanted: std::collections::HashSet<&str> = unique.into_iter().collect();
            let all = Self::all_symbols_in(&conn, generation)?;
            return Ok(all
                .into_iter()
                .filter(|sym| wanted.contains(sym.name.as_str()))
                .collect());
        }

        const CHUNK_SIZE: usize = 500;
        let mut keyed: Vec<(i64, i64, StoredSymbol)> = Vec::new();
        for chunk in unique.chunks(CHUNK_SIZE) {
            let placeholders = (0..chunk.len())
                .map(|idx| format!("?{}", idx + 2))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "SELECT r.row_id, n.ord_in_file, n.name, n.qualified_name, n.kind, p.path,
                        n.span_start, n.span_end, n.is_exported, f.content_hash
                 FROM payload_nodes n
                 JOIN file_rows r
                   ON r.payload_id = n.payload_id
                  AND ?1 >= r.valid_from AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                 JOIN file_payloads f ON f.payload_id = r.payload_id
                 JOIN paths p ON p.id = r.file_id
                 WHERE n.name IN ({placeholders})"
            );
            let mut stmt = conn.prepare(&sql)?;
            let gen_param = i64::from(generation);
            let mut param_values: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(chunk.len() + 1);
            param_values.push(&gen_param);
            for name in chunk {
                param_values.push(name);
            }
            let rows = stmt.query_map(rusqlite::params_from_iter(param_values), |row| {
                let row_id: i64 = row.get(0)?;
                let ord_in_file: i64 = row.get(1)?;
                let name: String = row.get(2)?;
                let path: String = row.get(5)?;
                let (span_start, span_end) = checked_span(&path, &name, row.get(6)?, row.get(7)?)?;
                Ok((
                    row_id,
                    ord_in_file,
                    StoredSymbol {
                        name,
                        qualified_name: row.get(3)?,
                        kind: row.get(4)?,
                        path,
                        span_start,
                        span_end,
                        is_exported: row.get::<_, i64>(8)? != 0,
                        content_hash: row.get::<_, i64>(9)? as u64,
                    },
                ))
            })?;
            for item in rows {
                keyed.push(item?);
            }
        }
        keyed.sort_unstable_by_key(|(row_id, ord_in_file, _)| (*row_id, *ord_in_file));
        Ok(keyed.into_iter().map(|(_, _, sym)| sym).collect())
    }

    fn all_symbols_in(snapshot: &Connection, gen: u32) -> Result<Vec<StoredSymbol>> {
        let mut stmt = snapshot.prepare(
            // `ORDER BY r.row_id, n.ord_in_file` is the order v27 wrote the
            // symbols in: carried files where they were, files this build
            // rewrote after them (see `MIGRATION_V27_TO_V28`).
            "SELECT n.name, n.qualified_name, n.kind, p.path,
                    n.span_start, n.span_end, n.is_exported, f.content_hash
             FROM generations g
             JOIN file_rows r
               ON g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
             JOIN payload_nodes n ON n.payload_id = r.payload_id
             JOIN file_payloads f ON f.payload_id = r.payload_id
             JOIN paths p ON p.id = r.file_id
             WHERE g.id = ?1
             ORDER BY r.row_id, n.ord_in_file",
        )?;
        let rows = stmt.query_map(params![gen], |row| {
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
        })?;
        rows.collect()
    }

    pub fn search_symbols(&self, query: &str, limit: usize) -> Result<Vec<StoredSymbol>> {
        let conn = lock_conn(&self.conn)?;
        let (snapshot, gen) = match Self::latest_snapshot(&conn)? {
            Some(pinned) => pinned,
            None => return Ok(Vec::new()),
        };
        Self::search_symbols_locked(&snapshot, gen, query, limit)
    }

    /// The rows, and the count they were drawn from, against **one** generation.
    ///
    /// `count_search_symbols` and `search_symbols` each resolved "the latest
    /// generation" independently, taking and releasing the connection lock on
    /// their own. A writer committing between them — which is precisely what
    /// the daemon does while a client queries — split the answer across two
    /// generations: the count described the old one and the rows the new one.
    ///
    /// `Response` states the contract that breaks: clients enforce
    /// `shown + hidden == total`. When the newer generation matched more rows
    /// than the older one counted, `total` came back *smaller* than `shown`,
    /// `total.saturating_sub(shown)` clamped `hidden` to zero, and the response
    /// claimed `truncated: false` over a list that was neither complete nor
    /// consistent. Measured before this existed: `shown=40 hidden=0 total=1`.
    ///
    /// One lock and one explicitly pinned generation for every read, so the
    /// answer describes a single snapshot. Returns `None` when the store holds
    /// no generation at all, which is a different answer from an empty page.
    pub fn search_page(&self, query: &str, limit: usize) -> Result<Option<SearchPage>> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, generation)) = Self::latest_snapshot(&conn)? else {
            return Ok(None);
        };
        Ok(Some(SearchPage {
            generation,
            total: Self::count_search_symbols_locked(&snapshot, generation, query)?,
            rows: Self::search_symbols_locked(&snapshot, generation, query, limit)?,
            repo_root: self.generation_repo_root_in(&snapshot, generation)?,
            // Inside the same snapshot as the rows and the count, through the
            // one reader that strips the summary's two vectors in SQLite. A
            // search that finds nothing is only a completed check if the corpus
            // it searched was complete, and that is the fact this carries.
            analysis: self.analysis_disclosure_in(&snapshot, generation)?,
            narrowing: None,
        }))
    }

    pub(super) fn generation_repo_root_in(
        &self,
        snapshot: &Connection,
        generation: u32,
    ) -> Result<Option<String>> {
        if let Some(ref override_root) = self.repo_root_override {
            return Ok((!override_root.is_empty()).then(|| override_root.clone()));
        }
        if let Some(seeded) = Self::seeded_repo_root_in(snapshot)? {
            return Ok(Some(seeded));
        }
        let root: Option<Option<String>> = snapshot
            .query_row(
                "SELECT repo_root FROM generations WHERE id = ?1",
                params![generation],
                |row| row.get(0),
            )
            .optional()?;
        Ok(root.flatten().filter(|root| !root.is_empty()))
    }

    fn search_symbols_locked(
        conn: &Connection,
        gen: u32,
        query: &str,
        limit: usize,
    ) -> Result<Vec<StoredSymbol>> {
        if query.trim().is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let match_query = fts_match_query(query)?;
        let mut stmt = conn
            .prepare(&format!(
                "SELECT n.name, n.qualified_name, n.kind, p.path,
                    n.span_start, n.span_end, n.is_exported, f.content_hash
             FROM nodes_fts
             CROSS JOIN payload_nodes n
               ON n.payload_id = {FTS_PAYLOAD_SQL} AND n.ord_in_file = {FTS_ORD_SQL}
             JOIN file_rows r ON r.payload_id = n.payload_id
             JOIN generations g
               ON g.id = ?1 AND g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
             JOIN paths p ON p.id = r.file_id
             JOIN file_payloads f ON f.payload_id = r.payload_id
             WHERE nodes_fts MATCH ?2
             ORDER BY bm25(nodes_fts), p.path, n.name, n.span_start
             LIMIT ?3",
            ))
            .map_err(|error| Self::fts_verdict(conn, error))?;
        let rows = stmt
            .query_map(params![gen, match_query, sqlite_limit(limit)], |row| {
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
            })
            .map_err(|error| Self::fts_verdict(conn, error))?;
        let page = rows
            .collect::<Result<Vec<_>>>()
            .map_err(|error| Self::fts_verdict(conn, error))?;
        if page.is_empty() {
            Self::require_searchable_index(conn, gen)
                .map_err(|error| Self::fts_verdict(conn, error))?;
        }
        Ok(page)
    }

    pub fn count_search_symbols(&self, query: &str) -> Result<u32> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(0);
        };
        Self::count_search_symbols_locked(&snapshot, gen, query)
    }

    fn count_search_symbols_locked(conn: &Connection, gen: u32, query: &str) -> Result<u32> {
        if query.trim().is_empty() {
            return Ok(0);
        }
        let match_query = fts_match_query(query)?;
        // CROSS JOIN pins the FTS table as the outer loop. As a plain JOIN,
        // SQLite 3.45 (the bundled version) leads with the membership table on
        // `generation_id` and re-scans full-text storage once per member row:
        // 12.7s at 200k rows, against 1.7ms for the match alone. A subquery
        // does not help because the planner flattens it. `search_symbols`
        // avoids this only by accident, via `ORDER BY bm25(...)`.
        let count: i64 = conn
            .query_row(
                &format!(
                    "SELECT COUNT(*)
             FROM nodes_fts
             CROSS JOIN file_rows r ON r.payload_id = {FTS_PAYLOAD_SQL}
             JOIN generations g
               ON g.id = ?1 AND g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
             WHERE nodes_fts MATCH ?2"
                ),
                params![gen, match_query],
                |row| row.get(0),
            )
            .map_err(|error| Self::fts_verdict(conn, error))?;
        if count == 0 {
            Self::require_searchable_index(conn, gen)
                .map_err(|error| Self::fts_verdict(conn, error))?;
        }
        u32::try_from(count).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, count))
    }

    /// Files of one generation as `(path, language)`, ordered by path.
    fn indexed_files_in(snapshot: &Connection, generation: u32) -> Result<IndexedFiles> {
        let mut stmt = snapshot.prepare(
            "SELECT p.path, f.language
             FROM generation_files f
             JOIN paths p ON p.id = f.file_id
             WHERE f.generation_id = ?1
             ORDER BY p.path",
        )?;
        let files = stmt
            .query_map(params![generation], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<IndexedFiles>>()?;
        Ok(files)
    }

    /// The generation a keyword scope must be checked against, with its files.
    ///
    /// The caller then passes this generation id to [`Self::search_page_in`],
    /// so the refusal and the page describe one snapshot.
    pub fn latest_scope_inputs(&self) -> Result<Option<(u32, Option<String>, IndexedFiles)>> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, generation)) = Self::latest_snapshot_paused(&conn)? else {
            return Ok(None);
        };
        let files = Self::indexed_files_in(&snapshot, generation)?;
        let root = self.generation_repo_root_in(&snapshot, generation)?;
        Ok(Some((generation, root, files)))
    }

    /// [`Self::search_page`] against a generation the caller already pinned.
    ///
    /// The existence check, the count, the page and the two disclosures read
    /// one deferred snapshot ([`Self::generation_snapshot`]), so a prune that
    /// commits mid-call cannot turn a hit into `total: 0, rows: []`. `None` is
    /// a generation the snapshot did not hold.
    ///
    /// `narrowing` of `None`, or one with every list empty, runs the unfiltered
    /// statements unchanged. A set filter joins the same generation's paths and
    /// files so the count and the page see one filtered set — applying the
    /// filter to a page the full-text index already cut would make `total`
    /// describe a different corpus from `rows`.
    pub fn search_page_in(
        &self,
        generation: u32,
        query: &str,
        limit: usize,
        narrowing: Option<&KeywordNarrowing>,
    ) -> Result<Option<SearchPage>> {
        let conn = lock_conn(&self.conn)?;
        let Some(snapshot) = Self::generation_snapshot(&conn, generation)? else {
            return Ok(None);
        };
        let active = narrowing.filter(|filter| filter.active());
        let (total, rows, applied) = if let Some(filter) = active {
            Self::search_narrowed(&snapshot, generation, query, limit, filter)?
        } else {
            (
                Self::count_search_symbols_locked(&snapshot, generation, query)?,
                Self::search_symbols_locked(&snapshot, generation, query, limit)?,
                None,
            )
        };
        Ok(Some(SearchPage {
            generation,
            total,
            rows,
            repo_root: self.generation_repo_root_in(&snapshot, generation)?,
            analysis: self.analysis_disclosure_in(&snapshot, generation)?,
            narrowing: applied,
        }))
    }

    /// Literal sites whose value equals `query`, or contains it anywhere.
    ///
    /// `None` when the store holds no generation. The comparison is binary, so
    /// `Session.` does not match `session.`. At most `page_cap` rows are
    /// loaded; `total` is the full count either way.
    pub fn search_literals(
        &self,
        query: &str,
        exact: bool,
        page_cap: usize,
    ) -> Result<Option<LiteralPage>> {
        if query.is_empty() {
            return Err(refusal("literals requires a non-empty query"));
        }
        if query.contains('\0') {
            return Err(refusal("literals query contains NUL"));
        }
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, generation)) = Self::latest_snapshot(&conn)? else {
            return Ok(None);
        };
        let (predicate, mut params) = literal_predicate(generation, query, exact);
        let count_sql = format!("SELECT COUNT(*) FROM {LITERAL_SITES} WHERE {predicate}");
        // These statements read the literal sites and never `nodes_fts`, so a
        // corrupt read here is not index damage and is not worded as such.
        let count: i64 =
            snapshot.query_row(&count_sql, params_from_iter(params.iter()), |row| {
                row.get(0)
            })?;
        let total =
            u32::try_from(count).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, count))?;
        let page_sql = format!(
            "SELECT p.path, l.line, l.span_start, x.text, q.text, n.text
             FROM {LITERAL_SITES}
             JOIN paths p ON p.id = r.file_id
             LEFT JOIN literal_values x ON x.id = l.value_id
             LEFT JOIN symbol_texts q   ON q.id = l.owner_id
             LEFT JOIN symbol_texts n   ON n.id = l.name_id
             WHERE {predicate}
             ORDER BY p.path, l.line, l.span_start, x.text, q.text
             LIMIT ?"
        );
        let limit = i64::try_from(page_cap.max(1)).unwrap_or(i64::MAX);
        params.push(Box::new(limit));
        let mut stmt = snapshot.prepare(&page_sql)?;
        let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
            Ok(StoredLiteral {
                file_path: row.get(0)?,
                line: u32::try_from(row.get::<_, i64>(1)?).unwrap_or(u32::MAX),
                span_start: u32::try_from(row.get::<_, i64>(2)?).unwrap_or(u32::MAX),
                value: row.get(3)?,
                qualified_name: row.get(4)?,
                symbol_name: row.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(Some(LiteralPage { total, rows: out }))
    }

    fn search_narrowed(
        conn: &Connection,
        generation: u32,
        query: &str,
        limit: usize,
        filter: &KeywordNarrowing,
    ) -> Result<(u32, Vec<StoredSymbol>, Option<SearchNarrowing>)> {
        let present = distinct_kinds(conn, generation, filter)?;
        let missing: Vec<String> = filter
            .kinds
            .iter()
            .filter(|kind| !present.contains(kind.as_str()))
            .cloned()
            .collect();
        if !missing.is_empty() {
            let place = if filter.paths.is_empty() && filter.languages.is_empty() {
                "in the indexed repository"
            } else {
                "under the path/language"
            };
            let listed = if present.is_empty() {
                "(none)".to_string()
            } else {
                present.iter().cloned().collect::<Vec<_>>().join(", ")
            };
            return Err(refusal(format!(
                "kinds entry {missing:?} labels no symbol {place}; kinds present: {listed}"
            )));
        }
        if query.trim().is_empty() {
            let narrowing = Self::narrowing_counts(conn, generation, filter)?;
            return Ok((0, Vec::new(), Some(narrowing)));
        }
        let match_query = fts_match_query(query)?;
        let mut count_sql = format!(
            "SELECT COUNT(*)
             FROM nodes_fts
             CROSS JOIN payload_nodes n
               ON n.payload_id = {FTS_PAYLOAD_SQL} AND n.ord_in_file = {FTS_ORD_SQL}
             JOIN file_rows r ON r.payload_id = n.payload_id
             JOIN generations g
               ON g.id = ? AND g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
             JOIN paths p ON p.id = r.file_id
             JOIN file_payloads f ON f.payload_id = r.payload_id
             WHERE nodes_fts MATCH ?",
        );
        let mut count_params: Vec<Box<dyn ToSql>> = vec![
            Box::new(i64::from(generation)),
            Box::new(match_query.clone()),
        ];
        append_narrowing(&mut count_sql, &mut count_params, filter);
        let count: i64 = conn
            .query_row(&count_sql, params_from_iter(count_params.iter()), |row| {
                row.get(0)
            })
            .map_err(|error| Self::fts_verdict(conn, error))?;
        if count == 0 {
            Self::require_searchable_index(conn, generation)
                .map_err(|error| Self::fts_verdict(conn, error))?;
        }
        let total =
            u32::try_from(count).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(0, count))?;
        let mut page_sql = format!(
            "SELECT n.name, n.qualified_name, n.kind, p.path,
                    n.span_start, n.span_end, n.is_exported, f.content_hash
             FROM nodes_fts
             CROSS JOIN payload_nodes n
               ON n.payload_id = {FTS_PAYLOAD_SQL} AND n.ord_in_file = {FTS_ORD_SQL}
             JOIN file_rows r ON r.payload_id = n.payload_id
             JOIN generations g
               ON g.id = ? AND g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
             JOIN paths p ON p.id = r.file_id
             JOIN file_payloads f ON f.payload_id = r.payload_id
             WHERE nodes_fts MATCH ?",
        );
        let mut page_params: Vec<Box<dyn ToSql>> =
            vec![Box::new(i64::from(generation)), Box::new(match_query)];
        append_narrowing(&mut page_sql, &mut page_params, filter);
        page_sql.push_str(" ORDER BY bm25(nodes_fts), p.path, n.name, n.span_start LIMIT ?");
        page_params.push(Box::new(sqlite_limit(limit)));
        let mut stmt = conn
            .prepare(&page_sql)
            .map_err(|error| Self::fts_verdict(conn, error))?;
        let mapped = stmt
            .query_map(params_from_iter(page_params.iter()), |row| {
                stored_symbol_from_row(row)
            })
            .map_err(|error| Self::fts_verdict(conn, error))?;
        let mut rows = Vec::new();
        for row in mapped {
            rows.push(row.map_err(|error| Self::fts_verdict(conn, error))?);
        }
        if rows.is_empty() {
            Self::require_searchable_index(conn, generation)
                .map_err(|error| Self::fts_verdict(conn, error))?;
        }
        let narrowing = Self::narrowing_counts(conn, generation, filter)?;
        Ok((total, rows, Some(narrowing)))
    }

    fn narrowing_counts(
        conn: &Connection,
        generation: u32,
        filter: &KeywordNarrowing,
    ) -> Result<SearchNarrowing> {
        let corpus_files: i64 = conn.query_row(
            "SELECT COUNT(*) FROM generation_files WHERE generation_id = ?1",
            params![generation],
            |row| row.get(0),
        )?;
        let corpus_symbols: i64 = conn.query_row(
            "SELECT COUNT(*) FROM generation_nodes WHERE generation_id = ?1",
            params![generation],
            |row| row.get(0),
        )?;
        let files: i64 = if filter.paths.is_empty() && filter.languages.is_empty() {
            let mut sql = String::from(
                "SELECT COUNT(DISTINCT n.file_id) FROM generation_nodes n
                 WHERE n.generation_id = ?",
            );
            let mut params: Vec<Box<dyn ToSql>> = vec![Box::new(i64::from(generation))];
            append_kinds(&mut sql, &mut params, &filter.kinds);
            conn.query_row(&sql, params_from_iter(params.iter()), |row| row.get(0))?
        } else {
            let mut sql = String::from(
                "SELECT COUNT(*) FROM generation_files f
                 JOIN paths p ON p.id = f.file_id
                 WHERE f.generation_id = ?",
            );
            let mut params: Vec<Box<dyn ToSql>> = vec![Box::new(i64::from(generation))];
            append_paths(&mut sql, &mut params, &filter.paths);
            append_languages(&mut sql, &mut params, &filter.languages);
            conn.query_row(&sql, params_from_iter(params.iter()), |row| row.get(0))?
        };
        let mut symbol_sql = String::from(
            "SELECT COUNT(*) FROM generation_nodes n
             JOIN paths p ON p.id = n.file_id
             JOIN generation_files f
               ON f.generation_id = n.generation_id AND f.file_id = n.file_id
             WHERE n.generation_id = ?",
        );
        let mut symbol_params: Vec<Box<dyn ToSql>> = vec![Box::new(i64::from(generation))];
        append_narrowing(&mut symbol_sql, &mut symbol_params, filter);
        let symbols: i64 =
            conn.query_row(&symbol_sql, params_from_iter(symbol_params.iter()), |row| {
                row.get(0)
            })?;
        Ok(SearchNarrowing {
            paths: filter.paths.clone(),
            languages: filter.languages.clone(),
            kinds: filter.kinds.clone(),
            files: u32::try_from(files).unwrap_or(u32::MAX),
            symbols: u32::try_from(symbols).unwrap_or(u32::MAX),
            corpus_files: u32::try_from(corpus_files).unwrap_or(u32::MAX),
            corpus_symbols: u32::try_from(corpus_symbols).unwrap_or(u32::MAX),
        })
    }

    pub fn latest_path_is_indexed(&self, path: &str) -> Result<bool> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(false);
        };
        snapshot.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM generation_files f
                JOIN paths p ON p.id = f.file_id
                WHERE f.generation_id = ?1 AND p.path = ?2
             )",
            params![gen, path],
            |row| row.get::<_, i64>(0).map(|value| value != 0),
        )
    }

    pub fn latest_file(&self, path: &str) -> Result<Option<StoredFile>> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(None);
        };
        Self::file_in(&snapshot, gen, path)
    }

    fn file_in(snapshot: &Connection, gen: u32, path: &str) -> Result<Option<StoredFile>> {
        let raw: Option<(String, String, i64, String, String)> = snapshot
            .query_row(
                "SELECT p.path, f.language, f.content_hash,
                        f.parse_outcome_json, f.engine_json
                 FROM generation_files f
                 JOIN paths p ON p.id = f.file_id
                 WHERE f.generation_id = ?1 AND p.path = ?2",
                params![gen, path],
                |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                },
            )
            .optional()?;
        raw.map(|(path, language, content_hash, parse_json, engine_json)| {
            let (parse_outcome, engine) = decode_stored_outcome(&path, &parse_json, &engine_json)?;
            Ok(StoredFile {
                path,
                language,
                content_hash: content_hash as u64,
                parse_outcome,
                engine,
            })
        })
        .transpose()
    }

    /// Load the canonical extraction payloads for the latest generation. This
    /// supports differential re-resolution without touching unchanged files.
    /// Qualified names a test runner invokes in the latest generation.
    ///
    /// The `RuntimeEntryPoint` wiring annotations whose details
    /// [`devmap_extract::wiring::is_test_harness_reason`] recognises, read
    /// without decoding whole extractions. `affected_tests` runs on every
    /// hook-driven query, and a full [`Self::latest_extractions`] decode there
    /// would cost more than the walk it serves.
    ///
    /// Since schema 29 the extraction is a compressed blob, which SQL cannot
    /// look inside, so the annotations this query wants are stored beside it
    /// (`file_payloads.entry_wiring_json`, written with the payload) and the
    /// query reads those: no payload is decompressed. A payload with no stored
    /// entry wiring (`NULL`, a row some other writer inserted) is the one case
    /// that still decodes its document, so the answer never depends on who
    /// wrote the row. The test-harness judgement stays here, where it was.
    pub fn latest_test_entry_symbols(&self) -> Result<std::collections::HashSet<String>> {
        use crate::payload_codec::{entry_wiring_of_document, StoredDocument};
        enum RawWiring {
            WiringJson(String),
            Document(StoredDocument),
        }
        let raw_rows = {
            let conn = lock_conn(&self.conn)?;
            let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
                return Ok(std::collections::HashSet::new());
            };
            // The CASE reads the document only for a row with no stored entry
            // wiring; for every other row the column is never loaded.
            let mut stmt = snapshot.prepare(
                "SELECT p.entry_wiring_json, pa.path,
                        CASE WHEN p.entry_wiring_json IS NULL THEN p.extraction_json END
                 FROM generation_file_rows m
                 JOIN file_payloads p ON p.payload_id = m.payload_id
                 JOIN paths pa ON pa.id = m.file_id
                 WHERE m.generation_id = ?1
                   AND (p.entry_wiring_json IS NULL OR p.entry_wiring_json <> '[]')",
            )?;
            let rows = stmt.query_map(params![gen], |row| {
                let path: String = row.get(1)?;
                let raw = match row.get::<_, Option<String>>(0)? {
                    Some(json) => RawWiring::WiringJson(json),
                    None => {
                        RawWiring::Document(StoredDocument::from_value(row.get_ref(2)?, &path)?)
                    }
                };
                Ok((raw, path))
            })?;
            rows.collect::<Result<Vec<_>>>()?
        };
        let mut symbols = std::collections::HashSet::new();
        for (raw, path) in raw_rows {
            let json = match raw {
                RawWiring::WiringJson(json) => json,
                RawWiring::Document(document) => {
                    let document = document.into_json(&path)?;
                    entry_wiring_of_document(&document, &path)?
                }
            };
            let wiring: Vec<devmap_extract::model::WiringAnnotation> = serde_json::from_str(&json)
                .map_err(|error| {
                    refusal(format!("stored wiring for {path} is invalid: {error}"))
                })?;
            symbols.extend(
                wiring
                    .into_iter()
                    .filter(|annotation| {
                        annotation.kind == devmap_extract::model::WiringKind::RuntimeEntryPoint
                            && devmap_extract::wiring::is_test_harness_reason(&annotation.details)
                    })
                    .map(|annotation| annotation.target_symbol),
            );
        }
        Ok(symbols)
    }

    pub fn latest_extractions(&self) -> Result<Vec<Extraction>> {
        Ok(self
            .latest_extractions_until(&mut || false)?
            .unwrap_or_default())
    }

    /// [`Self::latest_extractions`], abandoned when `stop` says so.
    ///
    /// Raw `StoredDocument` payloads are fetched under the SQLite connection
    /// mutex, then the mutex is released before zstd inflation and JSON
    /// deserialization run in parallel on Rayon. `stop` is checked per row
    /// while reading from SQLite and before each parallel decode chunk.
    /// `None` means stopped; an empty vector still means "no generation".
    pub fn latest_extractions_until(
        &self,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<Option<Vec<Extraction>>> {
        self.latest_extractions_as_until(stop)
    }

    /// [`Self::latest_extractions_until`], each stored document deserialized
    /// into the caller's `T` instead of the whole [`Extraction`].
    ///
    /// For a reader that uses a few of its fields: every field `T` does not
    /// declare is stepped over rather than allocated. The document is still
    /// read to its end, so one that is not JSON is refused as before.
    pub fn latest_extractions_as_until<T: serde::de::DeserializeOwned + Send>(
        &self,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<Option<Vec<T>>> {
        use rayon::prelude::*;

        let raw_rows: Vec<(crate::payload_codec::StoredDocument, String)> = {
            let conn = lock_conn(&self.conn)?;
            let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
                return Ok(Some(Vec::new()));
            };
            let mut stmt = snapshot.prepare(
                "SELECT f.extraction_json, p.path
                 FROM generation_files f
                 JOIN paths p ON p.id = f.file_id
                 WHERE f.generation_id = ?1
                 ORDER BY p.path",
            )?;
            let rows = stmt.query_map(params![gen], |row| {
                let path: String = row.get(1)?;
                let doc = crate::payload_codec::StoredDocument::from_value(row.get_ref(0)?, &path)?;
                Ok((doc, path))
            })?;
            let mut collected = Vec::new();
            for row in rows {
                if stop() {
                    return Ok(None);
                }
                collected.push(row?);
            }
            collected
        };

        const DECODE_CHUNK: usize = 64;
        let mut extractions = Vec::with_capacity(raw_rows.len());
        let mut iter = raw_rows.into_iter();
        loop {
            let chunk: Vec<_> = iter.by_ref().take(DECODE_CHUNK).collect();
            if chunk.is_empty() {
                break;
            }
            if stop() {
                return Ok(None);
            }
            let decoded: Result<Vec<T>> = chunk
                .into_par_iter()
                .map(|(doc, path)| {
                    let json = doc.into_json(&path)?;
                    serde_json::from_str(&json).map_err(|error| {
                        refusal(format!("stored extraction for {path} is invalid: {error}"))
                    })
                })
                .collect();
            let decoded = decoded?;
            super::record_extraction_json_decodes(decoded.len());
            self.latest_extractions_rows_decoded
                .fetch_add(decoded.len() as u64, std::sync::atomic::Ordering::Relaxed);
            extractions.extend(decoded);
        }
        Ok(Some(extractions))
    }

    /// Stream every stored [`Extraction`] of the latest generation one row at a
    /// time via `visit`, stopping early when `stop` returns `true`.
    ///
    /// Unlike [`Self::latest_extractions_until`], this never materializes a
    /// `Vec<Extraction>` in RAM: each decoded [`Extraction`] is handed to
    /// `visit` and dropped before the next row is decoded. `stop` is checked
    /// before each row is decoded. Returns `Ok(true)` if the full generation
    /// (including an empty store with no generation) was visited, or `Ok(false)`
    /// if `stop` halted iteration early.
    pub fn visit_latest_extractions_until<F>(
        &self,
        stop: &mut dyn FnMut() -> bool,
        mut visit: F,
    ) -> Result<bool>
    where
        F: FnMut(Extraction),
    {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(true);
        };
        let mut stmt = snapshot.prepare(
            "SELECT f.extraction_json, p.path
             FROM generation_files f
             JOIN paths p ON p.id = f.file_id
             WHERE f.generation_id = ?1
             ORDER BY p.path",
        )?;
        let mut rows = stmt.query(params![gen])?;
        loop {
            if stop() {
                return Ok(false);
            }
            let Some(row) = rows.next()? else {
                break;
            };
            if stop() {
                return Ok(false);
            }
            let path: String = row.get(1)?;
            let json = crate::payload_codec::decode_value(row.get_ref(0)?, &path)?;
            let extraction: Extraction = serde_json::from_str(json.as_ref()).map_err(|error| {
                refusal(format!("stored extraction for {path} is invalid: {error}"))
            })?;
            super::record_extraction_json_decodes(1);
            visit(extraction);
        }
        Ok(true)
    }

    /// Count matching indexed files for the latest generation and stream
    /// `(file_path, language, engine_json, symbols)` in `ORDER BY p.path` from
    /// `file_rows`, `paths`, `file_payloads`, and `payload_nodes` without
    /// decoding `file_payloads.extraction_json`.
    ///
    /// When `file_path` is `Some(path)`, filters in SQL with `WHERE p.path = ?1`.
    /// `engine_json` is only fetched when `language = 'c'`. Streaming stops
    /// immediately when `visit` returns `ControlFlow::Break(())`.
    /// Returns the total count of matching indexed files in the latest
    /// generation (0 if no generation exists).
    pub fn stream_latest_snapshot_files<F>(
        &self,
        file_path: Option<&str>,
        mut visit: F,
    ) -> Result<u32>
    where
        F: FnMut(super::StoredSnapshotFile) -> std::ops::ControlFlow<()>,
    {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen_id)) = Self::latest_snapshot(&conn)? else {
            return Ok(0);
        };

        let total_i64: i64 = match file_path {
            Some(path) => snapshot.query_row(
                "SELECT COUNT(*)
                   FROM paths p
                   JOIN file_rows r ON r.file_id = p.id
                  WHERE p.path = ?1
                    AND r.valid_from <= ?2
                    AND (r.valid_to IS NULL OR ?2 < r.valid_to)",
                params![path, gen_id],
                |row| row.get(0),
            )?,
            None => snapshot.query_row(
                "SELECT COUNT(*)
                   FROM file_rows r
                  WHERE r.valid_from <= ?1
                    AND (r.valid_to IS NULL OR ?1 < r.valid_to)",
                params![gen_id],
                |row| row.get(0),
            )?,
        };
        let total = u32::try_from(total_i64.max(0)).unwrap_or(u32::MAX);
        if total == 0 {
            return Ok(0);
        }

        let mut files_stmt = match file_path {
            Some(_) => snapshot.prepare(
                "SELECT p.path, r.payload_id
                   FROM paths p
                   JOIN file_rows r ON r.file_id = p.id
                  WHERE p.path = ?1
                    AND r.valid_from <= ?2
                    AND (r.valid_to IS NULL OR ?2 < r.valid_to)
                  ORDER BY p.path ASC",
            )?,
            None => snapshot.prepare(
                "SELECT p.path, r.payload_id
                   FROM file_rows r
                   JOIN paths p ON p.id = r.file_id
                  WHERE r.valid_from <= ?1
                    AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                  ORDER BY p.path ASC",
            )?,
        };
        let mut payload_meta_stmt = snapshot.prepare(
            "SELECT language, CASE WHEN language = 'c' THEN engine_json ELSE NULL END
               FROM file_payloads
              WHERE payload_id = ?1",
        )?;
        let mut nodes_stmt = snapshot.prepare(
            "SELECT name, qualified_name, kind, is_exported
               FROM payload_nodes
              WHERE payload_id = ?1
                AND kind != 'File'
              ORDER BY ord_in_file ASC",
        )?;

        let mut file_rows = match file_path {
            Some(path) => files_stmt.query(params![path, gen_id])?,
            None => files_stmt.query(params![gen_id])?,
        };
        while let Some(row) = file_rows.next()? {
            let path: String = row.get(0)?;
            let payload_id: i64 = row.get(1)?;
            let (language, engine_json): (String, Option<String>) =
                payload_meta_stmt.query_row(params![payload_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            let mut node_rows = nodes_stmt.query(params![payload_id])?;
            let mut symbols = Vec::new();
            while let Some(nrow) = node_rows.next()? {
                symbols.push(super::StoredSnapshotSymbol {
                    name: nrow.get(0)?,
                    qualified_name: nrow.get(1)?,
                    kind: nrow.get(2)?,
                    is_exported: nrow.get::<_, i64>(3)? != 0,
                });
            }
            if visit(super::StoredSnapshotFile {
                file_path: path,
                language,
                engine_json,
                symbols,
            })
            .is_break()
            {
                break;
            }
        }

        Ok(total)
    }

    /// Find symbol definitions in the latest generation whose `name` or
    /// `qualified_name` matches `full_target` or `bare` directly from
    /// `payload_nodes` (prefiltered via `nodes_fts`), without decoding
    /// `file_payloads.extraction_json`.
    ///
    /// Falls back to scanning `payload_nodes` directly if `nodes_fts` cannot be
    /// queried (e.g. damaged FTS index) or `bare` has no FTS5-indexable tokens.
    pub fn find_symbol_definitions_matching(
        &self,
        full_target: &str,
        bare: &str,
    ) -> Result<Vec<StoredSymbolDefinition>> {
        let full_target = full_target.trim();
        let bare = bare.trim();
        if full_target.is_empty() || bare.is_empty() {
            return Ok(Vec::new());
        }
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(Vec::new());
        };

        let name_matches = |candidate: &str| -> bool {
            let c = candidate.trim();
            if c.is_empty() {
                return false;
            }
            if c == full_target || c == bare {
                return true;
            }
            c.strip_suffix(bare).is_some_and(|prefix| {
                prefix.ends_with("::") || prefix.ends_with('.') || prefix.ends_with('/')
            })
        };

        // Try `nodes_fts` prefilter first when `bare` has alphanumeric tokens
        // that FTS5's unicode61 tokenizer indexes.
        let candidates: Option<Vec<StoredSymbolDefinition>> = if bare
            .chars()
            .any(char::is_alphanumeric)
        {
            match fts_match_query(bare) {
                Ok(match_query) => {
                    let sql = format!(
                            "SELECT DISTINCT p.path, f.language, n.name, n.qualified_name,
                                    n.kind, n.is_exported, n.ord_in_file
                             FROM nodes_fts
                             CROSS JOIN payload_nodes n
                               ON n.payload_id = {FTS_PAYLOAD_SQL} AND n.ord_in_file = {FTS_ORD_SQL}
                             JOIN file_rows r ON r.payload_id = n.payload_id
                             JOIN generations g
                               ON g.id = ?1 AND g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
                             JOIN paths p ON p.id = r.file_id
                             JOIN file_payloads f ON f.payload_id = r.payload_id
                             WHERE nodes_fts MATCH ?2
                             ORDER BY p.path, n.ord_in_file"
                        );
                    snapshot
                        .prepare(&sql)
                        .and_then(|mut stmt| {
                            let rows = stmt.query_map(params![gen, match_query], |row| {
                                Ok(StoredSymbolDefinition {
                                    file_path: row.get(0)?,
                                    language: row.get(1)?,
                                    name: row.get(2)?,
                                    qualified_name: row.get(3)?,
                                    kind: row.get(4)?,
                                    is_exported: row.get::<_, i64>(5)? != 0,
                                })
                            })?;
                            rows.collect::<Result<Vec<_>>>()
                        })
                        .ok()
                }
                Err(_) => None,
            }
        } else {
            None
        };

        let raw = match candidates {
            Some(rows) => rows,
            None => {
                let mut stmt = snapshot.prepare(
                    "SELECT p.path, f.language, n.name, n.qualified_name, n.kind, n.is_exported
                     FROM generations g
                     JOIN file_rows r
                       ON g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
                     JOIN payload_nodes n ON n.payload_id = r.payload_id
                     JOIN paths p ON p.id = r.file_id
                     JOIN file_payloads f ON f.payload_id = r.payload_id
                     WHERE g.id = ?1
                     ORDER BY p.path, n.ord_in_file",
                )?;
                let rows = stmt.query_map(params![gen], |row| {
                    Ok(StoredSymbolDefinition {
                        file_path: row.get(0)?,
                        language: row.get(1)?,
                        name: row.get(2)?,
                        qualified_name: row.get(3)?,
                        kind: row.get(4)?,
                        is_exported: row.get::<_, i64>(5)? != 0,
                    })
                })?;
                rows.collect::<Result<Vec<_>>>()?
            }
        };

        Ok(raw
            .into_iter()
            .filter(|def| name_matches(&def.name) || name_matches(&def.qualified_name))
            .collect())
    }

    /// Trimmed non-empty docstrings for the latest generation keyed by symbol
    /// qualified name, streamed one `file_payloads.extraction_json` row at a
    /// time and cached per generation id.
    ///
    /// Unlike [`Self::latest_extractions_until`], this decodes each file's JSON
    /// into a minimal projection containing only `symbols[].qualified_name` and
    /// `symbols[].docstring`, discarding each raw JSON buffer before reading
    /// the next row. Warm calls on the same generation return the cached `Arc`
    /// with zero `file_payloads` reads. `None` means `stop` tripped; an empty
    /// map means "no generation" (or no docstrings).
    pub fn latest_docstrings_until(
        &self,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<Option<std::sync::Arc<std::collections::HashMap<String, String>>>> {
        #[derive(serde::Deserialize)]
        struct DocstringExtraction {
            #[serde(default)]
            symbols: Vec<DocstringSymbol>,
        }

        #[derive(serde::Deserialize)]
        struct DocstringSymbol {
            qualified_name: String,
            #[serde(default)]
            docstring: Option<String>,
        }

        if stop() {
            return Ok(None);
        }
        let current = {
            let conn = lock_conn(&self.conn)?;
            Self::latest_generation_id_locked(&conn)?
        };
        let Some(current) = current else {
            return Ok(Some(std::sync::Arc::new(std::collections::HashMap::new())));
        };
        if let Ok(cache) = self.docstrings_cache.lock() {
            if let Some((generation, docstrings)) = cache.as_ref() {
                if *generation == current {
                    return Ok(Some(std::sync::Arc::clone(docstrings)));
                }
            }
        }

        let (gen, docstrings) = {
            let conn = lock_conn(&self.conn)?;
            let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
                return Ok(Some(std::sync::Arc::new(std::collections::HashMap::new())));
            };
            let mut stmt = snapshot.prepare(
                "SELECT f.extraction_json, p.path
                 FROM generation_files f
                 JOIN paths p ON p.id = f.file_id
                 WHERE f.generation_id = ?1
                 ORDER BY p.path",
            )?;
            let mut rows = stmt.query(params![gen])?;
            let mut docstrings = std::collections::HashMap::new();
            while let Some(row) = rows.next()? {
                if stop() {
                    return Ok(None);
                }
                let path: String = row.get(1)?;
                let json = crate::payload_codec::decode_value(row.get_ref(0)?, &path)?;
                let extraction: DocstringExtraction =
                    serde_json::from_str(&json).map_err(|error| {
                        refusal(format!("stored extraction for {path} is invalid: {error}"))
                    })?;
                for symbol in extraction.symbols {
                    if let Some(doc) = symbol
                        .docstring
                        .as_deref()
                        .map(str::trim)
                        .filter(|text| !text.is_empty())
                    {
                        docstrings.insert(symbol.qualified_name, doc.to_string());
                    }
                }
            }
            docstrings.shrink_to_fit();
            (gen, std::sync::Arc::new(docstrings))
        };

        if let Ok(mut cache) = self.docstrings_cache.lock() {
            *cache = Some((gen, std::sync::Arc::clone(&docstrings)));
        }
        Ok(Some(docstrings))
    }

    /// One file's stored extraction, or `None` when the latest generation does
    /// not contain it.
    ///
    /// `latest_extractions` deserialises every file in the generation — 1,300
    /// JSON payloads on this repository — which is the wrong shape for a
    /// question about one path. `None` distinguishes "this file is not
    /// indexed" from "this file is indexed and empty", and a preview has to
    /// tell those apart: against an unindexed file every symbol in the buffer
    /// is an addition, which is true but worth saying out loud rather than
    /// presenting as a diff against known content.
    pub fn latest_extraction_for_path_calls(&self) -> u64 {
        self.latest_extraction_for_path_calls
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    /// SQLite's `PRAGMA data_version` for this connection.
    pub fn data_version(&self) -> Result<i64> {
        let conn = lock_conn(&self.conn)?;
        conn.query_row("PRAGMA data_version", [], |row| row.get(0))
    }

    /// Qualified symbol names declared in the latest generation for each path
    /// in `paths`, read directly from `file_rows` and `payload_nodes` without
    /// decompressing or deserializing `generation_files.extraction_json`.
    pub fn latest_qualified_names_for_paths(
        &self,
        paths: &[String],
    ) -> Result<HashMap<String, BTreeSet<String>>> {
        if paths.is_empty() {
            return Ok(HashMap::new());
        }
        let unique: Vec<&str> = {
            let mut seen = BTreeSet::new();
            paths
                .iter()
                .map(String::as_str)
                .filter(|path| seen.insert(*path))
                .collect()
        };
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(HashMap::new());
        };
        let mut by_path: HashMap<String, BTreeSet<String>> = HashMap::new();
        for chunk in unique.chunks(Self::MAX_CALLER_BATCH) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT p.path, n.qualified_name
                 FROM paths p
                 JOIN file_rows r
                   ON r.file_id = p.id
                  AND ?1 >= r.valid_from
                  AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                 JOIN payload_nodes n ON n.payload_id = r.payload_id
                 WHERE p.path IN ({placeholders})"
            );
            let mut stmt = snapshot.prepare(&sql)?;
            let mut bound: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(chunk.len() + 1);
            bound.push(&gen);
            for path in chunk {
                bound.push(path);
            }
            let rows = stmt.query_map(rusqlite::params_from_iter(bound), |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (path, qualified_name) = row?;
                by_path.entry(path).or_default().insert(qualified_name);
            }
        }
        Ok(by_path)
    }

    pub fn latest_extraction_for_path(&self, path: &str) -> Result<Option<Extraction>> {
        self.latest_extraction_for_path_calls
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // The raw bytes are copied out under the connection guard and the
        // snapshot; zstd inflation and JSON parsing run after both are
        // released, so one large file does not hold the connection mutex.
        let doc: Option<crate::payload_codec::StoredDocument> = {
            let conn = lock_conn(&self.conn)?;
            let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
                return Ok(None);
            };
            snapshot
                .query_row(
                    "SELECT f.extraction_json
                     FROM generation_files f
                     JOIN paths p ON p.id = f.file_id
                     WHERE f.generation_id = ?1 AND p.path = ?2",
                    params![gen, path],
                    |row| crate::payload_codec::StoredDocument::from_value(row.get_ref(0)?, path),
                )
                .optional()?
        };
        let Some(doc) = doc else {
            return Ok(None);
        };
        let json = doc.into_json(path)?;
        let extraction = serde_json::from_str(&json).map_err(|error| {
            refusal(format!("stored extraction for {path} is invalid: {error}"))
        })?;
        Ok(Some(extraction))
    }

    /// Call edges whose *target* is one of `names`, excluding those originating
    /// in `exclude_file`.
    ///
    /// `names` are **qualified** names (`path::Symbol`), which is what
    /// `generation_edges.target_symbol` holds. Bare names match nothing here,
    /// and match nothing quietly: the query returns zero rows and the caller
    /// reports that nothing depends on the symbol.
    ///
    /// The exclusion is what makes the answer mean "who outside this file
    /// depends on these symbols". A file's own internal calls are not callers
    /// that a rewrite of that file would break — they are being rewritten too —
    /// and counting them inflates every preview of a self-contained module.
    ///
    /// An empty `names` returns no rows without touching the database, rather
    /// than building `IN ()`, which SQLite rejects.
    ///
    /// The threshold goes through [`checked_min_confidence`] *before* that
    /// shortcut. This was the one confidence-filtered edge query that skipped
    /// it, and skipping it is not a missing error message: rusqlite binds
    /// `f32::NAN` as a REAL, SQLite stores that as NULL, and the
    /// `CAST(ROUND(...)) >= CAST(ROUND(?3 * 1000))` predicate below is then
    /// NULL for every row — so the query returned `Ok(vec![])` and `preview`
    /// reported "no calls from other files are affected" for callers at
    /// confidence 1.00, while blaming the omission on the confidence floor.
    /// An empty edge list is also what a filter that ran returns, so the
    /// caller had no way to tell that the filter had not run at all.
    /// A large `names` is **chunked**, never refused and never truncated. Each
    /// name becomes one bind parameter, so an unchunked query with more than
    /// `SQLITE_MAX_VARIABLE_NUMBER` names failed to even prepare — surfacing
    /// `too many SQL variables` from the middle of a `preview`, naming neither
    /// the caller nor the limit. Truncating the list instead would have been
    /// worse: a dropped name contributes zero callers, which reads exactly like
    /// a symbol nothing depends on. Chunking keeps the answer complete and
    /// bounds only the statement, and the documented total order is restored
    /// across chunks by the sort below.
    /// How many callers `callers_of` would return, without building them.
    ///
    /// `preview` needs two numbers from the same query: the confident callers
    /// it lists, and how many more the confidence floor excluded. The second
    /// was obtained by calling `callers_of` again at floor 0.0 and taking
    /// `.len()` — materialising every matching `StoredEdge`, six `String`
    /// allocations apiece, to produce one integer. On this repository the
    /// busiest symbol has 918 callers, so previewing a file that declares one
    /// built ~1,836 rows and discarded all of them.
    ///
    /// Deliberately shares every filter, guard and chunk boundary with
    /// `callers_of` — including `checked_min_confidence`, so a NaN floor is
    /// refused here too rather than counting zero. `count_callers_of_matches_the_listing_it_replaces`
    /// pins the two against each other; a filter added to one and not the other
    /// fails that test rather than silently making the "hidden" number wrong.
    pub fn count_callers_of(
        &self,
        names: &[String],
        exclude_file: &str,
        min_confidence: f32,
    ) -> Result<usize> {
        let min_confidence = checked_min_confidence(min_confidence)?;
        if names.is_empty() {
            return Ok(0);
        }
        let unique: Vec<&String> = {
            let mut seen = BTreeSet::new();
            names.iter().filter(|name| seen.insert(*name)).collect()
        };
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(0);
        };
        Self::count_callers_in(&snapshot, gen, &unique, exclude_file, min_confidence)
    }

    fn count_callers_in(
        snapshot: &Connection,
        gen: u32,
        unique: &[&String],
        exclude_file: &str,
        min_confidence: f32,
    ) -> Result<usize> {
        let mut total: usize = 0;
        for chunk in unique.chunks(Self::MAX_CALLER_BATCH) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT COUNT(*)
                 FROM generation_edges e
                 JOIN paths sp ON sp.id = e.source_file_id
                 WHERE e.generation_id = ?1
                   AND e.edge_kind = 'Calls'
                   AND sp.path <> ?2
                   AND CAST(ROUND(e.confidence * 1000) AS INTEGER) >= CAST(ROUND(?3 * 1000) AS INTEGER)
                   AND e.target_symbol IN ({placeholders})"
            );
            let mut stmt = snapshot.prepare(&sql)?;
            let mut bound: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(chunk.len() + 3);
            bound.push(&gen);
            bound.push(&exclude_file);
            bound.push(&min_confidence);
            for name in chunk {
                bound.push(*name);
            }
            // Chunks partition the *names*, and each edge names one target, so
            // the per-chunk counts sum without double-counting — the same
            // property that makes `callers_of`'s chunked concatenation exact.
            let count: i64 = stmt.query_row(bound.as_slice(), |row| row.get(0))?;
            total += usize::try_from(count).unwrap_or(0);
        }
        Ok(total)
    }

    pub fn callers_of(
        &self,
        names: &[String],
        exclude_file: &str,
        min_confidence: f32,
    ) -> Result<Vec<StoredEdge>> {
        // Same guard as `latest_edges` and `latest_edges_for_file`: NaN cannot
        // be compared, and binding it makes SQLite evaluate `>= NULL` as NULL
        // so every row is rejected. The empty result that comes back is the
        // sentence "nothing calls this", produced by a filter that never ran —
        // and `dead_symbols.py` reads exactly that emptiness as proof a symbol
        // is unused. See `checked_min_confidence`.
        let min_confidence = checked_min_confidence(min_confidence)?;
        if names.is_empty() {
            return Ok(Vec::new());
        }
        // `IN` already ignores duplicates, so deduplicating preserves the
        // result exactly while making each edge belong to a single chunk.
        let unique: Vec<&String> = {
            let mut seen = BTreeSet::new();
            names.iter().filter(|name| seen.insert(*name)).collect()
        };
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(Vec::new());
        };
        Self::callers_in(&snapshot, gen, &unique, exclude_file, min_confidence)
    }

    fn callers_in(
        snapshot: &Connection,
        gen: u32,
        unique: &[&String],
        exclude_file: &str,
        min_confidence: f32,
    ) -> Result<Vec<StoredEdge>> {
        let mut out: Vec<StoredEdge> = Vec::new();
        for chunk in unique.chunks(Self::MAX_CALLER_BATCH) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT sp.path, tp.path, e.source_symbol, e.target_symbol,
                        e.edge_kind, e.confidence, e.resolution
                 FROM generation_edges e
                 JOIN paths sp ON sp.id = e.source_file_id
                 JOIN paths tp ON tp.id = e.target_file_id
                 WHERE e.generation_id = ?1
                   AND e.edge_kind = 'Calls'
                   AND sp.path <> ?2
                   AND CAST(ROUND(e.confidence * 1000) AS INTEGER) >= CAST(ROUND(?3 * 1000) AS INTEGER)
                   AND e.target_symbol IN ({placeholders})"
            );
            let mut stmt = snapshot.prepare(&sql)?;
            let mut bound: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(chunk.len() + 3);
            bound.push(&gen);
            bound.push(&exclude_file);
            bound.push(&min_confidence);
            for name in chunk {
                bound.push(*name);
            }
            let rows = stmt.query_map(bound.as_slice(), |row| {
                Ok(StoredEdge {
                    source_file: row.get(0)?,
                    target_file: row.get(1)?,
                    source_symbol: row.get(2)?,
                    target_symbol: row.get(3)?,
                    edge_kind: row.get(4)?,
                    confidence: row.get(5)?,
                    resolution: row.get(6)?,
                })
            })?;
            for row in rows {
                out.push(row?);
            }
        }
        // The order the single-statement form got from SQL, restored in Rust so
        // a chunked answer and an unchunked one are byte-identical.
        out.sort_by(|left, right| {
            right
                .confidence
                .total_cmp(&left.confidence)
                .then_with(|| left.target_symbol.cmp(&right.target_symbol))
                .then_with(|| left.source_file.cmp(&right.source_file))
                .then_with(|| left.source_symbol.cmp(&right.source_symbol))
        });
        Ok(out)
    }

    pub fn latest_edges_for_file(
        &self,
        path: &str,
        min_confidence: f32,
    ) -> Result<Vec<StoredEdge>> {
        let min_confidence = checked_min_confidence(min_confidence)?;
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(Vec::new());
        };
        Self::edges_for_file_in(&snapshot, gen, path, min_confidence, EdgeSide::Either)
    }

    /// A file's own *dependencies*: the edges written in it (`source` is the
    /// file), plus a count of edges pointing at it from other files.
    ///
    /// Outbound only, because the question is "what does this depend on". The
    /// either-endpoint read ([`Self::latest_edges_for_file`]), ordered by
    /// confidence, put a file's callers first, so a budgeted page answered a
    /// different question than the tool name asked. The inbound count is the
    /// disclosure that those rows exist and were left out.
    ///
    /// Dependencies must not attach an old parse outcome to a newer edge set.
    pub fn file_edges(&self, path: &str, min_confidence: f32) -> Result<Option<FileEdges>> {
        let min_confidence = checked_min_confidence(min_confidence)?;
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, generation)) = Self::latest_snapshot(&conn)? else {
            return Ok(None);
        };
        let Some(file) = Self::file_in(&snapshot, generation, path)? else {
            return Ok(None);
        };
        Ok(Some(FileEdges {
            generation,
            file,
            edges: Self::edges_for_file_in(
                &snapshot,
                generation,
                path,
                min_confidence,
                EdgeSide::Outbound,
            )?,
            inbound_edges: Self::inbound_edge_count_in(
                &snapshot,
                generation,
                path,
                min_confidence,
            )?,
            analysis: self.analysis_disclosure_in(&snapshot, generation)?,
        }))
    }

    /// Edges from other files into `path`, at or above `min_confidence`.
    fn inbound_edge_count_in(
        snapshot: &Connection,
        gen: u32,
        path: &str,
        min_confidence: f32,
    ) -> Result<usize> {
        let count: i64 = snapshot.query_row(
            "SELECT COUNT(*)
             FROM generation_edges e
             JOIN paths sp ON sp.id = e.source_file_id
             JOIN paths tp ON tp.id = e.target_file_id
             WHERE e.generation_id = ?1
               AND tp.path = ?2 AND sp.path <> ?2
               AND CAST(ROUND(e.confidence * 1000) AS INTEGER) >= CAST(ROUND(?3 * 1000) AS INTEGER)",
            params![gen, path, min_confidence],
            |row| row.get(0),
        )?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// [`Self::edges_for_file_in`]'s statement: generation, file id, floor.
    pub(super) fn edges_for_file_sql(side: EdgeSide) -> String {
        // One indexed column per arm. `source = ? OR target = ?` is one
        // statement SQLite answers by walking every edge of the generation
        // through the paths join. The second arm leaves out the edges the first
        // already returned, so an edge inside the file is read once.
        let arms = match side {
            EdgeSide::Outbound => {
                "SELECT * FROM generation_edges
                 WHERE generation_id = ?1 AND source_file_id = ?2"
            }
            EdgeSide::Either => {
                "SELECT * FROM generation_edges
                 WHERE generation_id = ?1 AND source_file_id = ?2
                 UNION ALL
                 SELECT * FROM generation_edges
                 WHERE generation_id = ?1 AND target_file_id = ?2 AND source_file_id <> ?2"
            }
        };
        format!(
            "SELECT sp.path, tp.path, e.source_symbol, e.target_symbol,
                    e.edge_kind, e.confidence, e.resolution
             FROM ({arms}) e
             JOIN paths sp ON sp.id = e.source_file_id
             JOIN paths tp ON tp.id = e.target_file_id
             WHERE CAST(ROUND(e.confidence * 1000) AS INTEGER) >= CAST(ROUND(?3 * 1000) AS INTEGER)
             ORDER BY e.confidence DESC, sp.path, tp.path,
                      e.source_symbol, e.target_symbol, e.edge_kind, e.ordinal"
        )
    }

    pub(super) fn edges_for_file_in(
        snapshot: &Connection,
        gen: u32,
        path: &str,
        min_confidence: f32,
        side: EdgeSide,
    ) -> Result<Vec<StoredEdge>> {
        let Some(file_id) = snapshot
            .query_row(
                "SELECT id FROM paths WHERE path = ?1",
                params![path],
                |row| row.get::<_, i64>(0),
            )
            .optional()?
        else {
            return Ok(Vec::new());
        };
        let mut stmt = snapshot.prepare(&Self::edges_for_file_sql(side))?;
        let rows = stmt.query_map(params![gen, file_id, min_confidence], |row| {
            Ok(StoredEdge {
                source_file: row.get(0)?,
                target_file: row.get(1)?,
                source_symbol: row.get(2)?,
                target_symbol: row.get(3)?,
                edge_kind: row.get(4)?,
                confidence: row.get(5)?,
                resolution: row.get(6)?,
            })
        })?;
        rows.collect()
    }

    /// Every edge in the latest generation at or above `min_confidence`.
    ///
    /// Materialised from [`Store::generation_edges`], which is the one read of
    /// a generation's edges: the rows a caller gets here are built from the
    /// index's interned columns rather than from a second query, so a filtered
    /// read and an indexed walk cannot describe different generations or
    /// disagree about the order they are in.
    ///
    /// This is the whole-generation shape, and it costs what a whole generation
    /// costs — six owned `String`s per row. Everything that only needs *some*
    /// rows should ask the index for those, which is what the query engine now
    /// does; this stays for the callers that genuinely want every row.
    pub fn latest_edges(&self, min_confidence: f32) -> Result<Vec<StoredEdge>> {
        // The confidence comparison is the SQL's, moved into Rust unchanged, so
        // a cached answer and a freshly-queried one cannot disagree — *given a
        // finite threshold*. That qualifier was missing and the claim was false:
        // on NaN the two implementations disagreed completely. Rust saturates
        // `(NaN * 1000.0).round() as i64` to 0 and admits everything; SQLite
        // stores NaN as NULL and `>= NULL` is NULL, so the SQL admits nothing.
        // A caller got "this depends on nothing" — a positive claim — from a
        // comparison that never ran. `checked_min_confidence` refuses the input
        // instead, so neither implementation is asked an unanswerable question.
        let min_confidence = checked_min_confidence(min_confidence)?;
        let Some(index) = self.generation_edges()? else {
            return Ok(Vec::new());
        };
        Ok((0..index.len() as u32)
            .filter(|id| index.admits(*id, min_confidence))
            .map(|id| index.stored_edge(id))
            .collect())
    }

    /// Adjacency over the latest generation's edges, built once per generation.
    ///
    /// `None` when no generation has been persisted. The returned index is a
    /// snapshot: it stays internally consistent — every edge in it comes from
    /// one generation — even if a build commits a newer one while a walk is
    /// running, and the next call after that build gets the newer generation
    /// because the memo is keyed by its id.
    ///
    /// Errors on an unknown stored edge kind or resolution label, which is
    /// where the per-request conversion used to fail: a store written by a
    /// binary that knows a kind or a tier this one does not is refused rather
    /// than half-read.
    ///
    /// Keyed by the generation the rows were *read from*, not by the one
    /// sampled before the load. This function asks the question twice — once to
    /// probe the memo, once inside the load's own snapshot — and a writer
    /// committing between the two made the entry `(N, edges of N+1)`: a key
    /// that can never be hit again, so the memo silently stopped being one
    /// until the next load rewrote it. Labelling the entry with the generation
    /// its rows came from makes the key mean what it says.
    /// Fetch `(source_symbol, target_symbol, edge_kind)` for edges matching any
    /// of `kinds` in the latest generation. Uses the cached in-memory edge index
    /// when already warm; otherwise queries `generation_edges` directly so
    /// cold CLI callers (`routes`, `shape-check`, `api-impact`) do not have to
    /// materialize all edges in the repository.
    pub fn latest_edges_by_kinds_until(
        &self,
        kinds: &[devmap_extract::model::EdgeKind],
        cancelled: &mut dyn FnMut() -> bool,
    ) -> Result<Option<Vec<(String, String, devmap_extract::model::EdgeKind)>>> {
        if cancelled() {
            return Ok(None);
        }
        if kinds.is_empty() {
            return Ok(Some(Vec::new()));
        }
        let current = {
            let conn = lock_conn(&self.conn)?;
            Self::latest_generation_id_locked(&conn)?
        };
        let Some(current) = current else {
            return Ok(Some(Vec::new()));
        };
        if let Ok(cache) = self.edge_index.lock() {
            if let Some((generation, index)) = cache.as_ref() {
                if *generation == current {
                    let mut out = Vec::new();
                    for eid in 0..index.len() as u32 {
                        if eid & 1023 == 0 && cancelled() {
                            return Ok(None);
                        }
                        let kind = index.kind(eid);
                        if kinds.contains(&kind) {
                            out.push((
                                index.source_symbol(eid).to_string(),
                                index.target_symbol(eid).to_string(),
                                kind,
                            ));
                        }
                    }
                    return Ok(Some(out));
                }
            }
        }
        let conn = lock_conn(&self.conn)?;
        let Some(gen_id) = Self::latest_generation_id_locked(&conn)? else {
            return Ok(Some(Vec::new()));
        };
        let placeholders = (0..kinds.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT source_symbol, target_symbol, edge_kind
             FROM generation_edges
             WHERE generation_id = ?1 AND edge_kind IN ({placeholders})"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut params_vec: Vec<rusqlite::types::Value> = Vec::with_capacity(kinds.len() + 1);
        params_vec.push(rusqlite::types::Value::Integer(gen_id as i64));
        for kind in kinds {
            params_vec.push(rusqlite::types::Value::Text(format!("{kind:?}")));
        }
        let mut rows = stmt.query(rusqlite::params_from_iter(params_vec))?;
        let mut out = Vec::new();
        let mut seen = 0usize;
        while let Some(row) = rows.next()? {
            seen += 1;
            if seen & 255 == 0 && cancelled() {
                return Ok(None);
            }
            let source: String = row.get(0)?;
            let target: String = row.get(1)?;
            let kind_str: String = row.get(2)?;
            let kind = crate::edge_index::edge_kind_from_stored(&kind_str).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    2,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?;
            out.push((source, target, kind));
        }
        Ok(Some(out))
    }

    pub fn generation_edges(&self) -> Result<Option<std::sync::Arc<GenerationEdges>>> {
        Ok(self.generation_edges_with_id()?.map(|(_, index)| index))
    }

    /// [`Self::generation_edges`], with the generation the index was built from.
    ///
    /// For a caller that pairs the walk with a second read — the unresolved
    /// ledger — and must make that read at the same generation, not at
    /// whichever one a daemon committed in between.
    pub fn generation_edges_with_id(
        &self,
    ) -> Result<Option<(u32, std::sync::Arc<GenerationEdges>)>> {
        let current = {
            let conn = lock_conn(&self.conn)?;
            Self::latest_generation_id_locked(&conn)?
        };
        let Some(current) = current else {
            return Ok(None);
        };
        if let Ok(cache) = self.edge_index.lock() {
            if let Some((generation, index)) = cache.as_ref() {
                if *generation == current {
                    return Ok(Some((current, std::sync::Arc::clone(index))));
                }
            }
        }
        let loaded_pair = match self.latest_edge_snapshot_uncached()? {
            Some(pair) => Some(pair),
            None => self.latest_edge_index_uncached()?,
        };
        let Some((loaded, index)) = loaded_pair else {
            return Ok(None);
        };
        let index = std::sync::Arc::new(index);
        if let Ok(mut cache) = self.edge_index.lock() {
            *cache = Some((loaded, std::sync::Arc::clone(&index)));
        }
        Ok(Some((loaded, index)))
    }

    /// Try to load and decode the precomputed `GenerationEdges` binary snapshot
    /// for the latest generation in one snapshot transaction.
    ///
    /// Returns `Ok(None)` when no generation exists, when the snapshot row is
    /// absent (e.g., an upgraded store whose generation predates v33), or when
    /// the stored blob fails format/integrity validation — in all such cases
    /// the caller falls back cleanly to [`Self::latest_edge_index_uncached`].
    ///
    /// Refuses, rather than falling back, when the snapshot names a file that
    /// has no `paths` row: the SQL read refuses that store too, and serving the
    /// snapshot would answer a damaged store as a healthy one.
    fn latest_edge_snapshot_uncached(&self) -> Result<Option<(u32, GenerationEdges)>> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(None);
        };
        let Some(index) = self.latest_edge_snapshot_in_tx(&snapshot, gen)? else {
            return Ok(None);
        };
        Ok(Some((gen, index)))
    }

    fn latest_edge_snapshot_in_tx(
        &self,
        snapshot: &Connection,
        gen: u32,
    ) -> Result<Option<GenerationEdges>> {
        if !Self::relation_is_table(snapshot, "generation_edge_snapshots")? {
            return Ok(None);
        }
        // O(1) guard against out-of-band SQL mutations to `edge_rows` (using
        // empty partial indexes on healthy stores): if any live row has a
        // confidence mismatch or missing resolution, fall back to the live SQL
        // scan so callers see the mutated rows rather than the stale snapshot.
        if Self::has_live_edge_anomaly(snapshot)? {
            return Ok(None);
        }
        let row: Option<(i64, i64, Vec<u8>)> = snapshot
            .query_row(
                "SELECT format_version, edge_count, snapshot_blob
                   FROM generation_edge_snapshots
                  WHERE generation_id = ?1",
                params![gen],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((format_version, stored_edge_count, blob)) = row else {
            return Ok(None);
        };
        if format_version != i64::from(crate::edge_index::EDGE_SNAPSHOT_FORMAT_VERSION)
            || stored_edge_count < 0
        {
            return Ok(None);
        }
        let analysis = self.analysis_disclosure_in(snapshot, gen)?;
        let index = match GenerationEdges::decode_snapshot(&blob, gen, analysis) {
            Ok(index) if index.len() as i64 == stored_edge_count => index,
            _ => return Ok(None),
        };
        // The blob carries each edge's file paths as text, so decoding it never
        // touches `paths`. The SQL read refuses an edge whose `paths` row is
        // gone (`PathRanks::rank_of`); without the same check here a damaged
        // store would be answered from the snapshot with every edge intact
        // under a successful status, and the two reads would disagree about
        // whether the store is readable at all. One keyed lookup per distinct
        // file the snapshot names keeps the check proportional to the files,
        // not to the edges.
        Self::refuse_snapshot_files_missing_from_paths(snapshot, gen, &index)?;
        Ok(Some(index))
    }

    /// Load and decode the precomputed [`crate::summary_snapshot::GenerationSummarySnapshot`]
    /// for `generation`, caching the most recently loaded generation in memory.
    ///
    /// Returns `Ok(None)` when `generation` does not exist (e.g. pruned mid-query),
    /// when `generation_summary_snapshots` is absent (pre-v41 store), when no
    /// snapshot row exists for `generation`, or when the stored blob fails
    /// format/integrity validation — in all such cases callers fall back cleanly
    /// to live SQLite queries.
    pub fn generation_summary_snapshot(
        &self,
        generation: u32,
    ) -> Result<Option<std::sync::Arc<crate::summary_snapshot::GenerationSummarySnapshot>>> {
        // Fast path: return cached snapshot if it matches `generation` AND
        // `generation` still exists in `generations` (so a pruned generation
        // never serves a stale cached summary).
        if let Ok(cache) = self.summary_snapshot.lock() {
            if let Some((cached_gen, snapshot)) = cache.as_ref() {
                if *cached_gen == generation {
                    let conn = lock_conn(&self.conn)?;
                    let exists: bool = conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM generations WHERE id = ?1)",
                        params![generation],
                        |row| row.get(0),
                    )?;
                    if exists {
                        return Ok(Some(std::sync::Arc::clone(snapshot)));
                    }
                    drop(conn);
                    drop(cache);
                    if let Ok(mut cache) = self.summary_snapshot.lock() {
                        *cache = None;
                    }
                    return Ok(None);
                }
            }
        }

        let decoded = {
            let conn = lock_conn(&self.conn)?;
            let Some(snapshot) = Self::generation_snapshot(&conn, generation)? else {
                return Ok(None);
            };
            if !Self::relation_is_table(&snapshot, "generation_summary_snapshots")? {
                return Ok(None);
            }
            let row: Option<(i64, Vec<u8>)> = snapshot
                .query_row(
                    "SELECT format_version, snapshot_blob
                       FROM generation_summary_snapshots
                      WHERE generation_id = ?1",
                    params![generation],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((format_version, blob)) = row else {
                return Ok(None);
            };
            if format_version != i64::from(crate::summary_snapshot::SUMMARY_SNAPSHOT_FORMAT_VERSION)
            {
                return Ok(None);
            }
            match crate::summary_snapshot::GenerationSummarySnapshot::decode_snapshot(
                &blob, generation,
            ) {
                Ok(parsed) => std::sync::Arc::new(parsed),
                Err(_) => return Ok(None),
            }
        };

        if let Ok(mut cache) = self.summary_snapshot.lock() {
            *cache = Some((generation, std::sync::Arc::clone(&decoded)));
        }
        Ok(Some(decoded))
    }

    /// Load and cache the precomputed [`crate::scoped_attribution::ScopedAttributionIndex`]
    /// for `generation`.
    ///
    /// Returns `Ok(None)` when `generation` does not exist (pruned mid-query),
    /// when a stored run does not decode, or when `generation` has no persisted
    /// buckets (e.g. a generation written before v43 or a clean generation with
    /// zero unattributed sites) — in all such cases callers fall back
    /// deterministically to
    /// [`Self::unattributed_sites_naming`].
    pub fn scoped_attribution_index(
        &self,
        generation: u32,
    ) -> Result<Option<std::sync::Arc<crate::scoped_attribution::ScopedAttributionIndex>>> {
        if let Ok(cache) = self.scoped_attribution_cache.lock() {
            if let Some((cached_gen, index)) = cache.as_ref() {
                if *cached_gen == generation {
                    let conn = lock_conn(&self.conn)?;
                    let exists: bool = conn.query_row(
                        "SELECT EXISTS(SELECT 1 FROM generations WHERE id = ?1)",
                        params![generation],
                        |row| row.get(0),
                    )?;
                    if exists {
                        return Ok(Some(std::sync::Arc::clone(index)));
                    }
                    drop(conn);
                    drop(cache);
                    if let Ok(mut cache) = self.scoped_attribution_cache.lock() {
                        *cache = None;
                    }
                    return Ok(None);
                }
            }
        }

        let loaded = {
            let conn = lock_conn(&self.conn)?;
            let Some(snapshot) = Self::generation_snapshot(&conn, generation)? else {
                return Ok(None);
            };
            let Some(buckets) = crate::attribution_chunks::load_all(&snapshot, generation)? else {
                return Ok(None);
            };
            if buckets.is_empty() {
                return Ok(None);
            }
            std::sync::Arc::new(crate::scoped_attribution::ScopedAttributionIndex::new(
                generation, buckets,
            ))
        };

        if let Ok(mut cache) = self.scoped_attribution_cache.lock() {
            *cache = Some((generation, std::sync::Arc::clone(&loaded)));
        }
        Ok(Some(loaded))
    }

    /// Batch-probe specific `(scope_kind, scope_id, callee_name)` buckets at
    /// `generation`, decoding only the stored runs that hold them.
    ///
    /// Returns `Ok(None)` when `generation` is absent, `generation` has no
    /// buckets at all, or any run read for a probe does not decode — in all such
    /// cases callers fall back deterministically to
    /// [`Self::unattributed_sites_naming`].
    pub fn scoped_attribution_buckets(
        &self,
        generation: u32,
        keys: &[crate::scoped_attribution::ScopedBucketKey],
    ) -> Result<
        Option<
            std::collections::BTreeMap<
                crate::scoped_attribution::ScopedBucketKey,
                crate::scoped_attribution::ScopedAttributionBucket,
            >,
        >,
    > {
        let conn = lock_conn(&self.conn)?;
        let Some(snapshot) = Self::generation_snapshot(&conn, generation)? else {
            return Ok(None);
        };
        if !crate::attribution_chunks::has_buckets(&snapshot, generation)? {
            return Ok(None);
        }
        crate::attribution_chunks::load_keys(&snapshot, generation, keys)
    }

    /// Batch-lookup `is_exported` for `(qualified_name, file)` pairs at
    /// `generation`. Returns `Ok(None)` if `generation` was pruned.
    ///
    /// If a symbol name appears multiple times in the files named, `true` wins
    /// (fail-closed: any exported definition requires exported-scope probing).
    pub fn symbol_export_status_at_generation(
        &self,
        generation: u32,
        symbols: &[(String, String)],
    ) -> Result<Option<std::collections::HashMap<String, bool>>> {
        let conn = lock_conn(&self.conn)?;
        let Some(snapshot) = Self::generation_snapshot(&conn, generation)? else {
            return Ok(None);
        };
        let mut out = std::collections::HashMap::new();
        let mut wanted: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for (name, file) in symbols {
            wanted.entry(file).or_default().insert(name);
        }
        let mut payload_of = snapshot.prepare(FILE_PAYLOAD_IN)?;
        let mut stmt = snapshot.prepare(
            "SELECT qualified_name, is_exported FROM payload_nodes WHERE payload_id = ?1",
        )?;
        for (file, names) in wanted {
            let Some(payload) = payload_of
                .query_row(params![i64::from(generation), file], |row| {
                    row.get::<_, i64>(0)
                })
                .optional()?
            else {
                continue;
            };
            let mut rows = stmt.query(params![payload])?;
            while let Some(row) = rows.next()? {
                let name = row.get_ref(0)?.as_str()?;
                if names.contains(name) {
                    let exported = row.get::<_, i64>(1)? != 0;
                    *out.entry(name.to_string()).or_insert(false) |= exported;
                }
            }
        }
        Ok(Some(out))
    }

    /// Batch-lookup source files that have an `Imports` edge targeting any of
    /// `target_files` at `generation`. Returns `Ok(None)` if `generation` was pruned.
    pub fn importing_files_for_targets(
        &self,
        generation: u32,
        target_files: &[String],
    ) -> Result<Option<std::collections::HashMap<String, BTreeSet<String>>>> {
        let conn = lock_conn(&self.conn)?;
        let Some(snapshot) = Self::generation_snapshot(&conn, generation)? else {
            return Ok(None);
        };
        let mut out: std::collections::HashMap<String, BTreeSet<String>> =
            std::collections::HashMap::new();
        if target_files.is_empty() {
            return Ok(Some(out));
        }
        let gen_i64 = i64::from(generation);
        let latest_id: Option<i64> =
            snapshot.query_row("SELECT MAX(id) FROM generations", [], |row| row.get(0))?;
        let is_latest = latest_id == Some(gen_i64);
        let validity = if is_latest {
            "e.valid_from <= ? AND e.valid_to IS NULL"
        } else {
            "e.valid_from <= ? AND (e.valid_to IS NULL OR e.valid_to > ?)"
        };
        let unique: Vec<&str> = {
            let mut seen = BTreeSet::new();
            target_files
                .iter()
                .map(String::as_str)
                .filter(|s| seen.insert(*s))
                .collect()
        };
        for chunk in unique.chunks(Self::MAX_CALLER_BATCH) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!(
                "SELECT DISTINCT tp.path, sp.path
                   FROM edge_rows e
                   JOIN paths sp ON sp.id = e.source_file_id
                   JOIN paths tp ON tp.id = e.target_file_id
                  WHERE {validity}
                    AND e.edge_kind = 'Imports'
                    AND tp.path IN ({placeholders})"
            );
            let mut stmt = snapshot.prepare(&sql)?;
            let mut values: Vec<rusqlite::types::Value> = Vec::with_capacity(chunk.len() + 2);
            values.push(rusqlite::types::Value::Integer(gen_i64));
            if !is_latest {
                values.push(rusqlite::types::Value::Integer(gen_i64));
            }
            values.extend(
                chunk
                    .iter()
                    .map(|p| rusqlite::types::Value::Text((*p).to_string())),
            );
            let mut rows = stmt.query(rusqlite::params_from_iter(values.iter()))?;
            while let Some(row) = rows.next()? {
                let target_file: String = row.get(0)?;
                let source_file: String = row.get(1)?;
                out.entry(target_file).or_default().insert(source_file);
            }
        }
        Ok(Some(out))
    }

    /// Refuse a decoded edge snapshot that names a file with no `paths` row.
    fn refuse_snapshot_files_missing_from_paths(
        snapshot: &Connection,
        gen: u32,
        index: &GenerationEdges,
    ) -> Result<()> {
        let files: BTreeSet<&str> = index
            .files(false)
            .chain(index.files(true))
            .map(|(file, _)| file)
            .collect();
        let mut present =
            snapshot.prepare_cached("SELECT EXISTS(SELECT 1 FROM paths WHERE path = ?1)")?;
        for file in files {
            let exists: bool = present.query_row(params![file], |row| row.get(0))?;
            if !exists {
                return Err(refusal(format!(
                    "generation {gen} has an edge on {file:?}, which is not in `paths`; \
                     the store is inconsistent and answering over the edges that \
                     remain would be a wrong answer rather than a partial one"
                )));
            }
        }
        Ok(())
    }

    /// Materialize and atomically write the `<db_path>.csr` zero-copy mmap sidecar
    /// for the store's latest generation, propagating filesystem and serialization
    /// errors. Returns `Ok(None)` for an in-memory store, a read-only store, or a
    /// store with no generations.
    pub fn write_latest_csr_sidecar_strict(&self) -> anyhow::Result<Option<std::path::PathBuf>> {
        if self.read_only {
            return Ok(None);
        }
        let Some(db_path) = self.db_path.as_deref() else {
            return Ok(None);
        };
        let Some((_, index)) = self.generation_edges_with_id()? else {
            return Ok(None);
        };
        let csr_path = Self::csr_sidecar_path(db_path);
        // `write_to_file` owns the one temp-then-rename layer (with the
        // directory fsync and the replaced file's mode), so the sidecar is
        // written straight to its final name.
        match index.to_csr_writer().write_to_file(&csr_path) {
            Ok(()) => Ok(Some(csr_path)),
            // Written, with its durability unconfirmed: say so, not "cannot write".
            Err(err)
                if err
                    .downcast_ref::<crate::csr::graph::CsrWrittenUnsynced>()
                    .is_some() =>
            {
                Err(err)
            }
            // The temp file was written and could not be placed.
            Err(err) => match err.downcast_ref::<crate::csr::graph::CsrPlaceFailed>() {
                Some(placed) => Err(anyhow::anyhow!(
                    "cannot place CSR sidecar {}: {}",
                    csr_path.display(),
                    placed.source
                )),
                None => Err(anyhow::anyhow!(
                    "cannot write CSR sidecar {}: {err}",
                    csr_path.display()
                )),
            },
        }
    }

    /// Best-effort wrapper around [`Self::write_latest_csr_sidecar_strict`] for
    /// opportunistic read-time caching, where an unwritable directory is not
    /// fatal. Errors from reading the generation's edges out of SQLite are still
    /// surfaced; only the filesystem write is best-effort.
    pub fn write_latest_csr_sidecar(&self) -> Result<Option<std::path::PathBuf>> {
        if self.read_only || self.db_path.is_none() {
            return Ok(None);
        }
        // A store with no readable edges is an error, not a missing sidecar.
        self.generation_edges_with_id()?;
        match self.write_latest_csr_sidecar_strict() {
            Ok(written) => Ok(written),
            // The sidecar is in place and valid; only the directory sync is
            // unconfirmed, and this wrapper's job is to have the file.
            Err(err) => Ok(err
                .downcast_ref::<crate::csr::graph::CsrWrittenUnsynced>()
                .map(|unsynced| unsynced.path.clone())),
        }
    }

    /// Open a zero-copy [`crate::csr::CsrGraphReader`] for the store's latest generation.
    ///
    /// If `<db_path>.csr` exists on disk and its stamped generation matches the store's
    /// latest generation, it is mapped directly via `mmap` without scanning `generation_edges`.
    /// Otherwise, it is materialized from `generation_edges_with_id()` (and cached to `<db_path>.csr`
    /// when writable).
    pub fn open_latest_csr_sidecar(&self) -> Result<Option<crate::csr::CsrGraphReader>> {
        let Some(current) = self.latest_generation_id()? else {
            return Ok(None);
        };
        if let Some(db_path) = self.db_path.as_deref() {
            let csr_path = Self::csr_sidecar_path(db_path);
            if csr_path.is_file() {
                if let Ok(reader) = crate::csr::CsrGraphReader::open_mmap(&csr_path) {
                    if reader.generation() == u64::from(current) {
                        return Ok(Some(reader));
                    }
                }
            }
            if !self.read_only {
                if let Ok(Some(written_path)) = self.write_latest_csr_sidecar() {
                    if let Ok(reader) = crate::csr::CsrGraphReader::open_mmap(&written_path) {
                        if reader.generation() == u64::from(current) {
                            return Ok(Some(reader));
                        }
                    }
                }
            }
        }
        let Some((_, index)) = self.generation_edges_with_id()? else {
            return Ok(None);
        };
        index
            .to_csr_reader()
            .map(Some)
            .map_err(|err| refusal(err.to_string()))
    }

    /// The latest generation's adjacency, read fresh, and the generation it
    /// came from.
    ///
    /// # Why this does not materialise the generation
    ///
    /// This read is the whole fixed cost of arriving at [`GenerationEdges`],
    /// which is what a one-shot `devmap impact` pays and never amortises — the
    /// index memo above is per *process*, and a CLI process asks one question.
    /// Measured on this repository's 102,239 edges, cold, minima of nine runs:
    /// arriving at the index cost **63.1 ms** and the walk that followed cost
    /// **1.5 ms**. The whole of a cold `impact` was arrival.
    ///
    /// Two shapes were paying for it, and both were proportional to the
    /// generation rather than to the answer:
    ///
    /// | part | cost |
    /// |---|---|
    /// | `ORDER BY confidence DESC, sp.path, tp.path, …` in SQLite | ~72 ms (removed earlier) |
    /// | the row scan and six owned `String`s per `StoredEdge` | ~41 ms |
    /// | four `HashMap<Box<str>, Vec<u32>>` over those rows | ~22 ms |
    ///
    /// A generation's rows are mostly repetition — 102,239 edges naming 17,869
    /// distinct symbols, 1,602 paths, 8 kinds and 7 resolution labels — and the
    /// row shape paid for that repetition twice, once copying the text and
    /// again hashing it. So the rows are never built: the cursor's borrowed
    /// `&str`s go straight into [`GenerationEdgesBuilder`], which interns each
    /// distinct string once and keeps six `u32`s per edge, and the adjacency
    /// becomes a counting sort over those ranks instead of four hash maps over
    /// the text. What a caller needs a row for it gets one row at a time, for
    /// the edges its answer actually contains.
    ///
    /// # Why the order is the same
    ///
    /// [`EdgeOrder::ReadOrder`] hands the ordering to `edge_read_order`, which
    /// is SQL's key for key and is the single owner of it — see the comparator.
    /// `the_rust_edge_order_is_the_sql_order_it_replaced` runs the removed
    /// statement verbatim against the same store and requires row-for-row
    /// agreement.
    fn latest_edge_index_uncached(&self) -> Result<Option<(u32, GenerationEdges)>> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(None);
        };
        let paths = PathRanks::read(&snapshot)?;
        let edge_count: i64 = snapshot.query_row(
            "SELECT COUNT(*) FROM edge_facts
              WHERE valid_from <= ?1 AND (valid_to IS NULL OR valid_to > ?1)",
            params![gen],
            |row| row.get(0),
        )?;
        // Ids are `u32`. A generation with more edges than that cannot be
        // addressed, and answering over a silently truncated prefix would be a
        // wrong answer rather than a bounded one.
        if edge_count > u32::MAX as i64 {
            return Err(refusal(format!(
                "generation {gen} holds {edge_count} edges, more than the {} an \
                 edge index can address; answering over a prefix of it would be \
                 a wrong answer rather than a bounded one",
                u32::MAX
            )));
        }
        let mut builder = GenerationEdgesBuilder::with_capacity(edge_count.max(0) as usize);
        // The `paths` table is read and ranked once — 1,602 rows — and every
        // edge then names its two files by rank. Interning the path *text* per
        // edge would hash 204,478 strings to learn 1,602 facts.
        let file_ranks: Vec<u32> = (0..paths.len())
            .map(|rank| builder.intern_file(paths.path_of(rank as u32)))
            .collect();
        let mut stmt = snapshot.prepare(
            "SELECT e.source_file_id, e.target_file_id, e.source_symbol,
                    e.target_symbol, e.edge_kind, e.confidence, e.resolution
             FROM generation_edges e
             WHERE e.generation_id = ?1",
        )?;
        let mut rows = stmt.query(params![gen])?;
        while let Some(row) = rows.next()? {
            // `rank_of` refuses an edge whose `paths` row is gone rather than
            // dropping it, which is what the `INNER JOIN` this replaced did:
            // an edge set with holes in it under a successful status, whose
            // holes then propagate as positive claims.
            let source_file = file_ranks[paths.rank_of(row.get(0)?)? as usize];
            let target_file = file_ranks[paths.rank_of(row.get(1)?)? as usize];
            builder
                .push_ranked(
                    source_file,
                    target_file,
                    row.get_ref(2)?.as_str()?,
                    row.get_ref(3)?.as_str()?,
                    row.get_ref(4)?.as_str()?,
                    row.get(5)?,
                    row.get_ref(6)?.as_str_or_null()?,
                )
                .map_err(|error| refusal(error.to_string()))?;
        }
        drop(rows);
        drop(stmt);
        // Read for `gen` specifically — the generation the rows came from,
        // which may already be behind the store's latest.
        let analysis = self.analysis_disclosure_in(&snapshot, gen)?;
        let index = builder
            .finish_with_stored_evidence(analysis, EdgeOrder::ReadOrder)
            .map_err(|error| refusal(error.to_string()))?
            .with_generation(gen);
        Ok(Some((gen, index)))
    }

    /// The callers of `names` and the unfiltered total, against one generation.
    ///
    /// `callers_of` and `count_callers_of` each open their own snapshot, so a
    /// caller that needs both numbers to agree cannot get that by calling them
    /// in sequence — which is what `preview` was doing. See [`CallersPage`].
    pub fn callers_page(
        &self,
        names: &[String],
        exclude_file: &str,
        min_confidence: f32,
    ) -> Result<Option<CallersPage>> {
        let min_confidence = checked_min_confidence(min_confidence)?;
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, generation)) = Self::latest_snapshot(&conn)? else {
            return Ok(None);
        };
        if names.is_empty() {
            return Ok(Some(CallersPage {
                generation,
                callers: Vec::new(),
                total_unfiltered: 0,
            }));
        }
        let unique: Vec<&String> = {
            let mut seen = BTreeSet::new();
            names.iter().filter(|name| seen.insert(*name)).collect()
        };
        Ok(Some(CallersPage {
            generation,
            callers: Self::callers_in(
                &snapshot,
                generation,
                &unique,
                exclude_file,
                min_confidence,
            )?,
            // The denominator is deliberately unfiltered: the difference from
            // `callers` is precisely what the floor excluded.
            total_unfiltered: Self::count_callers_in(
                &snapshot,
                generation,
                &unique,
                exclude_file,
                0.0,
            )?,
        }))
    }

    /// How much of the corpus one generation's analysis actually covered.
    ///
    /// The two big arrays are dropped *inside SQLite*, so they never cross into
    /// this process. `AnalysisDisclosure` already skipped them, but skipping is
    /// per token and there are 10 MB of tokens: measured on the benchmark
    /// corpus this column is 10,122,764 bytes and what survives the strip is
    /// 200. `dead_symbols` is the list being paged beside this; `communities`
    /// is the other unbounded array and no disclosure reads it.
    ///
    /// Absence and corruption stay distinguishable, which is the whole reason
    /// this is safe: `json_remove(NULL, ...)` is NULL, so a generation with no
    /// analysis still reads as none, while a malformed blob makes SQLite raise
    /// ("malformed JSON") rather than quietly returning NULL — a corrupt
    /// analysis must not read as an absent one.
    ///
    /// One owner because two readers of the same column would eventually
    /// disagree about which arrays to strip, and the caller that strips less
    /// pulls 10 MB per query without anything saying so.
    /// Lightweight [`AnalysisDisclosure`] for the latest generation, stripping
    /// the unbounded `dead_symbols` and `communities` arrays inside SQLite so
    /// callers checking corpus honesty pay ~200 bytes instead of decoding the
    /// full `AnalysisSummary`.
    pub fn latest_analysis_disclosure(&self) -> Result<Option<AnalysisDisclosure>> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, generation)) = Self::latest_snapshot(&conn)? else {
            return Ok(None);
        };
        self.analysis_disclosure_in(&snapshot, generation)
    }

    /// Count of `(pattern_recovered, parse_failed)` files in the latest
    /// generation. Reads only `generation_coverage_gaps`, never touching
    /// `file_payloads`.
    pub fn latest_ast_gap_counts(&self) -> Result<(usize, usize)> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, generation)) = Self::latest_snapshot(&conn)? else {
            return Ok((0, 0));
        };
        let mut stmt = snapshot.prepare(
            "SELECT gap, COUNT(*) FROM generation_coverage_gaps
             WHERE generation_id = ?1 AND gap IN ('pattern_recovered', 'parse_failed')
             GROUP BY gap",
        )?;
        let mut pattern_recovered = 0usize;
        let mut parse_failed = 0usize;
        let rows = stmt.query_map(params![generation], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (gap, count) = row?;
            let n = usize::try_from(count).unwrap_or(0);
            match gap.as_str() {
                "pattern_recovered" => pattern_recovered = n,
                "parse_failed" => parse_failed = n,
                _ => {}
            }
        }
        Ok((pattern_recovered, parse_failed))
    }

    fn analysis_disclosure_in(
        &self,
        snapshot: &Connection,
        generation: u32,
    ) -> Result<Option<AnalysisDisclosure>> {
        // Into the disclosure, not the whole summary: the summary embeds a
        // second copy of the dead-symbol list, so parsing it here would undo
        // the bound above. See `AnalysisDisclosure`.
        self.bounded_analysis_in(snapshot, generation)?
            .map(|json| {
                serde_json::from_str::<AnalysisDisclosure>(&json).map_err(|error| {
                    refusal(format!("stored generation analysis is invalid: {error}"))
                })
            })
            .transpose()
    }

    /// One generation's analysis document without its two unbounded arrays, or
    /// `None` when there is no such generation. The one read behind the
    /// disclosure, the dead clusters and the unwired scan.
    ///
    /// Held per (generation, stamp, age) in `Store::generation_checks`: one
    /// `ask` or `explore` asks for it two or three times, `dead` for all three
    /// parts of it, and every ask cost a parse of the whole document. A refusal
    /// is not held, so a corrupt document errors on every read.
    fn bounded_analysis_in(
        &self,
        snapshot: &Connection,
        generation: u32,
    ) -> Result<Option<std::sync::Arc<str>>> {
        let stamp = Self::connection_stamp(snapshot)?;
        if let Ok(checks) = self.generation_checks.lock() {
            if let Some(json) = Keyed::holds(&checks.bounded_analysis, generation, stamp) {
                return Ok(Some(std::sync::Arc::clone(json)));
            }
        }
        let excerpt = if self.analysis_meta_trusted(snapshot, generation)? {
            Self::analysis_excerpt_in(snapshot, generation)?
        } else {
            None
        };
        let json = match excerpt {
            Some(json) => Some(json),
            None => snapshot
                .query_row(
                    "SELECT json_remove(analysis_json, '$.dead_symbols', '$.communities')
                     FROM generations WHERE id = ?1",
                    params![generation],
                    |row| row.get::<_, String>(0),
                )
                .optional()?,
        };
        let Some(json) = json.map(std::sync::Arc::<str>::from) else {
            return Ok(None);
        };
        if let Ok(mut checks) = self.generation_checks.lock() {
            checks.bounded_analysis =
                Some(Keyed::new(generation, stamp, std::sync::Arc::clone(&json)));
        }
        Ok(Some(json))
    }

    /// Bytes read from each end of an analysis document by
    /// [`Self::analysis_excerpt_in`]. What follows the two arrays is 32 KB on
    /// this repository.
    const ANALYSIS_HEAD_BYTES: i64 = 256;
    const ANALYSIS_TAIL_BYTES: i64 = 256 * 1024;

    /// The same document [`Self::bounded_analysis_in`] gets from SQLite's
    /// `json_remove`, cut out of the stored text instead of parsed out of it.
    ///
    /// `json_remove` parses all 8.6 MB of this repository's document to return
    /// 32 KB. The two arrays sit side by side after three counters and before
    /// `status`, and `generation_analysis_meta` holds the exact text this
    /// generation's `status` was written as, so both cuts can be found without
    /// reading what lies between them.
    ///
    /// Only for a document [`Self::analysis_meta_trusted`] vouches for, which is
    /// what says that the part not looked at is still the JSON this store
    /// wrote. Given that, the cuts are proven and not guessed: the head is
    /// refused if anything in it opens a second object or an array, so
    /// `"dead_symbols":` in it is a top-level key; and the tail must close
    /// exactly one object at the document's last byte, which a `"status":`
    /// inside a nested object could not. Anything else is `None`, and the
    /// caller asks SQLite.
    pub(super) fn analysis_excerpt_in(
        snapshot: &Connection,
        generation: u32,
    ) -> Result<Option<String>> {
        if !Self::relation_is_table(snapshot, "generation_analysis_meta")? {
            return Ok(None);
        }
        let row: Option<(String, Vec<u8>, Vec<u8>)> = snapshot
            .query_row(
                "SELECT m.status_json,
                        substr(CAST(g.analysis_json AS BLOB), 1, ?2),
                        substr(CAST(g.analysis_json AS BLOB), -?3)
                   FROM generations g
                   JOIN generation_analysis_meta m ON m.generation_id = g.id
                  WHERE g.id = ?1",
                params![
                    generation,
                    Self::ANALYSIS_HEAD_BYTES,
                    Self::ANALYSIS_TAIL_BYTES
                ],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        Ok(row.and_then(|(status, head, tail)| analysis_excerpt(&status, &head, &tail)))
    }

    /// The abandoned cycles one generation's analysis recorded.
    ///
    /// `None` means the column could not be read as a scan: no analysis row, or
    /// a generation written before `dead_clusters` existed. That is *not* an
    /// empty scan, and the two must not render alike — an empty list is "the
    /// pass ran and found nothing", which is a finding.
    ///
    /// Deserialized on its own rather than through `AnalysisDisclosure`, which
    /// search, edge and status paths read and which has no use for a cluster
    /// list.
    fn dead_clusters_in(
        &self,
        snapshot: &Connection,
        generation: u32,
    ) -> Result<Option<DeadClusterScan>> {
        #[derive(serde::Deserialize)]
        struct Clusters {
            #[serde(default)]
            dead_clusters: Option<DeadClusterScan>,
        }
        let Some(json) = self.bounded_analysis_in(snapshot, generation)? else {
            return Ok(None);
        };
        // A malformed blob is an error, not an absence, for the same reason
        // `analysis_disclosure_in` refuses to round one to the other.
        serde_json::from_str::<Clusters>(&json)
            .map(|found| found.dead_clusters)
            .map_err(|error| refusal(format!("stored dead-cluster scan is invalid: {error}")))
    }

    /// The unwired-file scan one generation's analysis recorded.
    ///
    /// `None` means no analysis row or a generation written before `unwired`
    /// existed — never an empty scan. Deserialized on its own so
    /// unrelated query paths never pay to parse it.
    fn unwired_in(&self, snapshot: &Connection, generation: u32) -> Result<Option<UnwiredScan>> {
        #[derive(serde::Deserialize)]
        struct Unwired {
            #[serde(default)]
            unwired: Option<UnwiredScan>,
        }
        let Some(json) = self.bounded_analysis_in(snapshot, generation)? else {
            return Ok(None);
        };
        serde_json::from_str::<Unwired>(&json)
            .map(|found| found.unwired)
            .map_err(|error| refusal(format!("stored unwired scan is invalid: {error}")))
    }

    /// O(1) guard against out-of-band SQL mutations to `edge_rows` (using the
    /// empty partial indexes on healthy stores). Returns `true` if any live
    /// edge row has a confidence mismatch or missing resolution.
    fn has_live_edge_anomaly(snapshot: &Connection) -> Result<bool> {
        snapshot.query_row(
            &format!(
                "SELECT EXISTS(SELECT 1 FROM edge_rows WHERE {})
                     OR EXISTS(SELECT 1 FROM edge_rows WHERE {})",
                crate::schema::EDGE_MISSING_RESOLUTION_PREDICATE_SQL,
                crate::schema::EDGE_CONFIDENCE_MISMATCH_PREDICATE_SQL,
            ),
            [],
            |row| row.get::<_, i64>(0).map(|v| v != 0),
        )
    }

    /// Read the persisted [`UnwiredScan`] for `generation` from
    /// `generations.analysis_json` without decoding `file_payloads`.
    pub fn unwired_for_generation(&self, generation: u32) -> Result<Option<UnwiredScan>> {
        let conn = lock_conn(&self.conn)?;
        let Some(snapshot) = Self::generation_snapshot(&conn, generation)? else {
            return Ok(None);
        };
        self.unwired_in(&snapshot, generation)
    }

    /// Check whether v44 precomputed graph-intelligence tables are populated
    /// and clean for `generation`.
    ///
    /// Returns `Ok(None)` on pre-v44 stores, when `generation` has no
    /// `generation_intel_meta` row, or when out-of-band `edge_rows` mutations
    /// are detected via [`Self::has_live_edge_anomaly`].
    pub fn precomputed_intel_meta(&self, generation: u32) -> Result<Option<PrecomputedIntelMeta>> {
        let conn = lock_conn(&self.conn)?;
        let Some(snapshot) = Self::generation_snapshot(&conn, generation)? else {
            return Ok(None);
        };
        if !Self::relation_is_table(&snapshot, "generation_intel_meta")? {
            return Ok(None);
        }
        if Self::has_live_edge_anomaly(&snapshot)? {
            return Ok(None);
        }
        let row: Option<(i64, i64, i64)> = snapshot
            .query_row(
                "SELECT god_nodes_total, import_cycles_total, file_coupling_total
                   FROM generation_intel_meta
                  WHERE generation_id = ?1",
                params![generation],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((god_total, cycle_total, coupling_total)) = row else {
            return Ok(None);
        };
        if god_total < 0 || cycle_total < 0 || coupling_total < 0 {
            return Ok(None);
        }
        Ok(Some(PrecomputedIntelMeta {
            god_nodes_total: god_total as usize,
            import_cycles_total: cycle_total as usize,
            file_coupling_total: coupling_total as usize,
        }))
    }

    /// Read ranked `god_nodes` from v44 `generation_god_nodes` in O(k).
    ///
    /// Returns `(nodes, total_matching)` where `total_matching` is the exact
    /// pre-limit count (repo-wide when `scope` is `None`, or under `scope`
    /// when `scope` is `Some`). When `include_sizes` is `false`, `body_nodes`
    /// and `byte_span` are returned as `None` (matching `diagnostics`).
    pub fn precomputed_god_nodes(
        &self,
        generation: u32,
        scope: Option<&str>,
        limit: Option<usize>,
        include_sizes: bool,
    ) -> Result<(Vec<GodNode>, usize)> {
        let conn = lock_conn(&self.conn)?;
        let Some(snapshot) = Self::generation_snapshot(&conn, generation)? else {
            return Ok((Vec::new(), 0));
        };
        let limit_sql = match limit {
            Some(n) => format!(" LIMIT {}", sqlite_limit(n)),
            None => String::new(),
        };
        let map_row = |row: &rusqlite::Row<'_>| -> Result<GodNode> {
            let id: String = row.get(0)?;
            let (path, name) = devmap_analyze::god_node_path_and_name(&id);
            let path = path.to_string();
            let name = name.to_string();
            let body_nodes: Option<i64> = row.get(4)?;
            let byte_span: Option<i64> = row.get(5)?;
            Ok(GodNode {
                id,
                path,
                name,
                degree: row.get::<_, i64>(1)?.max(0) as u32,
                fan_in: row.get::<_, i64>(2)?.max(0) as u32,
                fan_out: row.get::<_, i64>(3)?.max(0) as u32,
                body_nodes: if include_sizes {
                    body_nodes.and_then(|v| u32::try_from(v).ok())
                } else {
                    None
                },
                byte_span: if include_sizes {
                    byte_span.and_then(|v| usize::try_from(v).ok())
                } else {
                    None
                },
            })
        };

        if let Some(raw_scope) = scope {
            let trimmed = raw_scope.trim_start_matches("./").trim_end_matches('/');
            if trimmed.is_empty() {
                return Ok((Vec::new(), 0));
            }
            let prefix_slash = format!("{trimmed}/");
            let prefix_upper = format!("{trimmed}0");
            let total: i64 = snapshot.query_row(
                "SELECT COUNT(*)
                   FROM paths p
                   JOIN generation_god_nodes g
                     ON g.generation_id = ?1 AND g.file_id = p.id
                  WHERE (p.path = ?2 OR (p.path >= ?3 AND p.path < ?4))",
                params![generation, trimmed, prefix_slash, prefix_upper],
                |row| row.get(0),
            )?;
            if total <= 0 || limit == Some(0) {
                return Ok((Vec::new(), total.max(0) as usize));
            }
            let sql = format!(
                "SELECT g.id, g.degree, g.fan_in, g.fan_out, g.body_nodes, g.byte_span
                   FROM paths p
                   JOIN generation_god_nodes g
                     ON g.generation_id = ?1 AND g.file_id = p.id
                  WHERE (p.path = ?2 OR (p.path >= ?3 AND p.path < ?4))
                  ORDER BY g.degree DESC, g.id ASC{limit_sql}"
            );
            let mut stmt = snapshot.prepare(&sql)?;
            let rows = stmt
                .query_map(
                    params![generation, trimmed, prefix_slash, prefix_upper],
                    map_row,
                )?
                .collect::<Result<Vec<_>>>()?;
            Ok((rows, total as usize))
        } else {
            let total: i64 = snapshot
                .query_row(
                    "SELECT god_nodes_total
                       FROM generation_intel_meta
                      WHERE generation_id = ?1",
                    params![generation],
                    |row| row.get(0),
                )
                .optional()?
                .unwrap_or(0);
            if total <= 0 || limit == Some(0) {
                return Ok((Vec::new(), total.max(0) as usize));
            }
            let sql = format!(
                "SELECT id, degree, fan_in, fan_out, body_nodes, byte_span
                   FROM generation_god_nodes
                  WHERE generation_id = ?1
                  ORDER BY degree DESC, id ASC{limit_sql}"
            );
            let mut stmt = snapshot.prepare(&sql)?;
            let rows = stmt
                .query_map(params![generation], map_row)?
                .collect::<Result<Vec<_>>>()?;
            Ok((rows, total as usize))
        }
    }

    /// Read ranked `circular_imports` from v44 `generation_import_cycles`.
    ///
    /// Returns `(cycles, total)` where `total` is the repo-wide count recorded
    /// in `generation_intel_meta`.
    pub fn precomputed_import_cycles(
        &self,
        generation: u32,
        limit: Option<usize>,
    ) -> Result<(Vec<ImportCycle>, usize)> {
        let conn = lock_conn(&self.conn)?;
        let Some(snapshot) = Self::generation_snapshot(&conn, generation)? else {
            return Ok((Vec::new(), 0));
        };
        let total: i64 = snapshot
            .query_row(
                "SELECT import_cycles_total
                   FROM generation_intel_meta
                  WHERE generation_id = ?1",
                params![generation],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        if total <= 0 || limit == Some(0) {
            return Ok((Vec::new(), total.max(0) as usize));
        }
        let limit_sql = match limit {
            Some(n) => format!(" LIMIT {}", sqlite_limit(n)),
            None => String::new(),
        };
        let sql = format!(
            "SELECT length, nodes_json
               FROM generation_import_cycles
              WHERE generation_id = ?1
              ORDER BY ordinal ASC{limit_sql}"
        );
        let mut stmt = snapshot.prepare(&sql)?;
        let mut rows = stmt.query(params![generation])?;
        let mut cycles = Vec::new();
        while let Some(row) = rows.next()? {
            let length: i64 = row.get(0)?;
            let nodes_json: String = row.get(1)?;
            let nodes: Vec<String> = serde_json::from_str(&nodes_json).map_err(|err| {
                refusal(format!("stored import cycle nodes_json is invalid: {err}"))
            })?;
            cycles.push(ImportCycle {
                length: usize::try_from(length).unwrap_or(nodes.len()),
                nodes,
            });
        }
        Ok((cycles, total as usize))
    }

    /// Look up static per-file coupling and symbol-size aggregates from v44
    /// `generation_file_coupling` for a set of churned file paths using PK
    /// point lookups.
    pub fn precomputed_file_coupling_for_paths(
        &self,
        generation: u32,
        paths: &[&str],
    ) -> Result<BTreeMap<String, FileCouplingRecord>> {
        if paths.is_empty() {
            return Ok(BTreeMap::new());
        }
        let conn = lock_conn(&self.conn)?;
        let Some(snapshot) = Self::generation_snapshot(&conn, generation)? else {
            return Ok(BTreeMap::new());
        };
        let mut stmt = snapshot.prepare(
            "SELECT fan_in, call_fan_in, symbol_count, total_body_nodes, total_symbol_bytes
               FROM generation_file_coupling
              WHERE generation_id = ?1 AND path = ?2",
        )?;
        let mut out = BTreeMap::new();
        for &path in paths {
            let record = stmt
                .query_row(params![generation, path], |row| {
                    let fan_in: i64 = row.get(0)?;
                    let call_fan_in: i64 = row.get(1)?;
                    let symbol_count: Option<i64> = row.get(2)?;
                    let total_body_nodes: Option<i64> = row.get(3)?;
                    let total_symbol_bytes: Option<i64> = row.get(4)?;
                    Ok(FileCouplingRecord {
                        path: path.to_string(),
                        fan_in: fan_in.max(0) as u32,
                        call_fan_in: call_fan_in.max(0) as u32,
                        symbol_count: symbol_count.and_then(|v| usize::try_from(v).ok()),
                        total_body_nodes: total_body_nodes.and_then(|v| u64::try_from(v).ok()),
                        total_symbol_bytes: total_symbol_bytes
                            .and_then(|v| usize::try_from(v).ok()),
                    })
                })
                .optional()?;
            if let Some(record) = record {
                out.insert(path.to_string(), record);
            }
        }
        Ok(out)
    }

    /// The dead-symbol rows and the analysis that qualifies them, against one
    /// generation. See [`DeadPage`].
    pub fn dead_page(&self, limit: usize) -> Result<Option<DeadPage>> {
        self.dead_page_filtered(limit, None)
    }

    /// Resolve the most recent persisted generation whose `head_sha` matches
    /// `head_sha` exactly. Returns `Ok(None)` when no persisted generation
    /// matches.
    pub fn generation_id_for_head_sha(&self, head_sha: &str) -> Result<Option<u32>> {
        if head_sha.is_empty() {
            return Ok(None);
        }
        let conn = lock_conn(&self.conn)?;
        conn.query_row(
            "SELECT id FROM generations WHERE head_sha = ?1 ORDER BY id DESC LIMIT 1",
            params![head_sha],
            |row| row.get(0),
        )
        .optional()
    }

    /// [`Self::dead_page`] narrowed in SQL by optional `paths`, `languages`,
    /// `kinds`, and `min_confidence` filters. `paths` and `languages` also
    /// filter `dead_clusters.unreachable_files` and `unwired.paths` against
    /// the same snapshot.
    pub fn dead_page_filtered(
        &self,
        limit: usize,
        filter: Option<&DeadFilter>,
    ) -> Result<Option<DeadPage>> {
        if let Some(f) = filter {
            checked_min_confidence(f.min_confidence)?;
        }
        let active_filter = filter.filter(|f| !f.is_empty());
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, generation)) = Self::latest_snapshot(&conn)? else {
            return Ok(None);
        };
        self.dead_page_in(&snapshot, generation, limit, active_filter)
            .map(Some)
    }

    /// [`Self::dead_page_filtered`] pinned to a caller-selected `generation`.
    ///
    /// Returns `Ok(None)` when `generation` is not persisted in this store
    /// (pruned or never written), rather than an empty page.
    pub fn dead_page_filtered_for_generation(
        &self,
        generation: u32,
        limit: usize,
        filter: Option<&DeadFilter>,
    ) -> Result<Option<DeadPage>> {
        if let Some(f) = filter {
            checked_min_confidence(f.min_confidence)?;
        }
        let active_filter = filter.filter(|f| !f.is_empty());
        let conn = lock_conn(&self.conn)?;
        let Some(snapshot) = Self::generation_snapshot(&conn, generation)? else {
            return Ok(None);
        };
        self.dead_page_in(&snapshot, generation, limit, active_filter)
            .map(Some)
    }

    fn dead_page_in(
        &self,
        snapshot: &Connection,
        generation: u32,
        limit: usize,
        active_filter: Option<&DeadFilter>,
    ) -> Result<DeadPage> {
        let analysis = self.analysis_disclosure_in(snapshot, generation)?;
        let mut dead_clusters = self.dead_clusters_in(snapshot, generation)?;
        let mut unwired = self.unwired_in(snapshot, generation)?;
        if let Some(f) = active_filter {
            if !f.paths.is_empty() || !f.languages.is_empty() {
                let lang_paths = if f.languages.is_empty() {
                    None
                } else {
                    Some(Self::file_paths_in_languages(
                        snapshot,
                        generation,
                        &f.languages,
                    )?)
                };
                let matches_file = |path: &str| {
                    let path_ok = f.paths.is_empty()
                        || f.paths.iter().any(|prefix| path_under_prefix(path, prefix));
                    let lang_ok = lang_paths
                        .as_ref()
                        .is_none_or(|admitted| admitted.contains(path));
                    path_ok && lang_ok
                };
                if let Some(ref mut scan) = dead_clusters {
                    scan.unreachable_files.retain(|p| matches_file(p));
                }
                if let Some(ref mut scan) = unwired {
                    scan.retain_paths(matches_file);
                }
            }
            if f.min_confidence > 0.0 {
                if let Some(ref mut scan) = unwired {
                    scan.filter_by_confidence(f.min_confidence);
                }
            }
        }
        Ok(DeadPage {
            generation,
            analysis,
            dead_clusters,
            unwired,
            rows: Self::dead_symbols_page_in(snapshot, generation, limit, active_filter)?,
            total_non_exempt: Self::count_dead_non_exempt_in(snapshot, generation, active_filter)?,
            excluded: Self::dead_excluded_in(snapshot, generation, active_filter)?,
        })
    }

    fn file_paths_in_languages(
        snapshot: &Connection,
        gen: u32,
        languages: &[String],
    ) -> Result<HashSet<String>> {
        let mut sql = String::from(
            "SELECT p.path
             FROM generation_files f
             JOIN paths p ON p.id = f.file_id
             WHERE f.generation_id = ?",
        );
        let mut params: Vec<Box<dyn ToSql>> = vec![Box::new(i64::from(gen))];
        append_languages(&mut sql, &mut params, languages);
        let mut stmt = snapshot.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
            row.get::<_, String>(0)
        })?;
        let mut set = HashSet::new();
        for row in rows {
            set.insert(row?);
        }
        Ok(set)
    }

    /// The ranked head of the non-exempt dead rows.
    ///
    /// The exempt filter and the limit both belong in SQL. `dead_symbols`
    /// discarded exempt rows in Rust after materialising every row of the
    /// generation, and then the budgeter kept a few dozen: measured at 80,000
    /// rows read to show 66, and on this repository 6,976 of 7,176 rows read
    /// were exempt and dropped on arrival. The work was proportional to the
    /// corpus, never to the answer.
    ///
    /// Ordering is unchanged. The old query sorted by `is_exempt` first, so
    /// filtering on it makes that key constant and leaves the surviving rows in
    /// exactly the order they already had.
    fn dead_symbols_page_in(
        snapshot: &Connection,
        gen: u32,
        limit: usize,
        filter: Option<&DeadFilter>,
    ) -> Result<Vec<DeadSymbolReport>> {
        let mut sql = String::from(
            "SELECT d.symbol_name, d.file_path, d.confidence, d.is_exempt, d.exemption_reason,
                    d.evidence_sites, d.evidence_path, d.evidence_byte,
                    d.test_reachability, d.test_caller_count
             FROM generation_dead_symbols d",
        );
        let mut params: Vec<Box<dyn ToSql>> = vec![Box::new(i64::from(gen))];
        append_dead_filter_clauses(&mut sql, &mut params, filter, false);
        sql.push_str(" ORDER BY d.confidence DESC, d.file_path, d.symbol_name, d.ordinal LIMIT ?");
        params.push(Box::new(i64::try_from(limit).unwrap_or(i64::MAX)));
        let mut stmt = snapshot.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
            let reach: Option<String> = row.get(8)?;
            let callers: Option<i64> = row.get(9)?;
            Ok(DeadSymbolReport {
                symbol_name: row.get(0)?,
                file_path: row.get(1)?,
                confidence: row.get(2)?,
                is_exempt: row.get::<_, i64>(3)? != 0,
                exemption_reason: row.get(4)?,
                evidence: dead_evidence_from(row, 5)?,
                delta_status: None,
                test_reachability: reach
                    .as_deref()
                    .and_then(devmap_analyze::TestReachability::from_str_opt),
                test_caller_count: callers.and_then(|c| u32::try_from(c).ok()),
            })
        })?;
        rows.collect()
    }

    /// The population `dead` never examined, per language, by reason token.
    ///
    /// Counted beside [`Self::count_dead_non_exempt_in`] and over the same
    /// rows: every exempt row of the generation, joined to its file's language.
    /// Grouped by the stored reason in SQL — the reasons are a small set of
    /// sentences per generation — and folded to tokens by
    /// [`devmap_analyze::exemption_token`], the one owner of that mapping.
    fn dead_excluded_in(
        snapshot: &Connection,
        gen: u32,
        filter: Option<&DeadFilter>,
    ) -> Result<ExcludedPopulation> {
        let mut sql = String::from(
            "SELECT COALESCE(f.language, ''), d.exemption_reason, COUNT(*)
             FROM generation_dead_symbols d
             LEFT JOIN paths p ON p.path = d.file_path
             LEFT JOIN generation_files f
                    ON f.generation_id = d.generation_id AND f.file_id = p.id
             WHERE d.generation_id = ? AND d.is_exempt = 1",
        );
        let mut params: Vec<Box<dyn ToSql>> = vec![Box::new(i64::from(gen))];
        if let Some(f) = filter {
            append_dead_paths(&mut sql, &mut params, &f.paths);
            append_languages(&mut sql, &mut params, &f.languages);
        }
        sql.push_str(" GROUP BY 1, 2");
        let mut stmt = snapshot.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?;
        let mut grouped = Vec::new();
        for row in rows {
            let (language, reason, count) = row?;
            grouped.push((language, reason, u64::try_from(count).unwrap_or(0)));
        }
        Ok(ExcludedPopulation::from_grouped_rows(grouped))
    }

    fn count_dead_non_exempt_in(
        snapshot: &Connection,
        gen: u32,
        filter: Option<&DeadFilter>,
    ) -> Result<usize> {
        let mut sql = String::from("SELECT COUNT(*) FROM generation_dead_symbols d");
        let mut params: Vec<Box<dyn ToSql>> = vec![Box::new(i64::from(gen))];
        append_dead_filter_clauses(&mut sql, &mut params, filter, false);
        snapshot.query_row(&sql, params_from_iter(params.iter()), |row| {
            row.get::<_, i64>(0).map(|count| count as usize)
        })
    }

    pub fn latest_dead_symbols(&self) -> Result<Vec<DeadSymbolReport>> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(Vec::new());
        };
        Self::dead_symbols_in(&snapshot, gen)
    }

    /// Bounded, non-exempt dead-symbol lookup for a single repository-relative
    /// file path in the latest generation.
    ///
    /// Used by latency-sensitive hooks (`PostToolUse`) to surface local dead
    /// symbols for an edited file without scanning the full repository.
    pub fn dead_symbols_for_file(&self, path: &str, limit: usize) -> Result<Vec<DeadSymbolReport>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(Vec::new());
        };
        let mut stmt = snapshot.prepare(
            "SELECT symbol_name, file_path, confidence, is_exempt, exemption_reason,
                    evidence_sites, evidence_path, evidence_byte,
                    test_reachability, test_caller_count
             FROM generation_dead_symbols
             WHERE generation_id = ?1
               AND file_path = ?2
               AND is_exempt = 0
             ORDER BY confidence DESC, symbol_name, ordinal
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![gen, path, limit as i64], |row| {
            let reach: Option<String> = row.get(8)?;
            let callers: Option<i64> = row.get(9)?;
            Ok(DeadSymbolReport {
                symbol_name: row.get(0)?,
                file_path: row.get(1)?,
                confidence: row.get(2)?,
                is_exempt: row.get::<_, i64>(3)? != 0,
                exemption_reason: row.get(4)?,
                evidence: dead_evidence_from(row, 5)?,
                delta_status: None,
                test_reachability: reach
                    .as_deref()
                    .and_then(devmap_analyze::TestReachability::from_str_opt),
                test_caller_count: callers.and_then(|c| u32::try_from(c).ok()),
            })
        })?;
        rows.collect()
    }

    /// Lightweight single-file check for whether any other file in the latest
    /// generation has an inbound edge at or above `min_confidence` targeting
    /// `path` (or, for Go files, targeting the file's synthetic `package:<dir>/`
    /// node). Returns `Ok(None)` if `path` is not indexed in the latest
    /// generation.
    pub fn file_has_local_importer(&self, path: &str, min_confidence: f32) -> Result<Option<bool>> {
        let min_confidence = checked_min_confidence(min_confidence)?;
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(None);
        };
        let Some(file) = Self::file_in(&snapshot, gen, path)? else {
            return Ok(None);
        };
        if Self::inbound_edge_count_in(&snapshot, gen, path, min_confidence)? > 0 {
            return Ok(Some(true));
        }
        if file.language == "go" {
            let dir = match path.rsplit_once('/') {
                Some((d, _)) => d,
                None => "",
            };
            // The resolver names the repository root's package `package:./<pkg>`
            // (`parent_dir` of a root file is `.`), never `package:/<pkg>`.
            let prefix = if dir.is_empty() {
                "package:./%".to_string()
            } else {
                format!("package:{dir}/%")
            };
            let pkg_count: i64 = snapshot.query_row(
                "SELECT COUNT(*)
                 FROM generation_edges e
                 JOIN paths sp ON sp.id = e.source_file_id
                 JOIN paths tp ON tp.id = e.target_file_id
                 WHERE e.generation_id = ?1
                   AND tp.path LIKE ?2
                   AND sp.path <> ?3
                   AND CAST(ROUND(e.confidence * 1000) AS INTEGER) >= CAST(ROUND(?4 * 1000) AS INTEGER)",
                params![gen, prefix, path, min_confidence],
                |row| row.get(0),
            )?;
            if pkg_count > 0 {
                return Ok(Some(true));
            }
        }
        Ok(Some(false))
    }

    /// Every dead-symbol row of a generation, exempt ones included.
    ///
    /// Deliberately unbounded and unfiltered: its callers compare whole
    /// generations for incremental-vs-cold equivalence, where an omitted row is
    /// the failure they exist to detect. The bounded, non-exempt read the query
    /// engine wants is [`Store::dead_symbols_page_in`].
    fn dead_symbols_in(snapshot: &Connection, gen: u32) -> Result<Vec<DeadSymbolReport>> {
        let mut stmt = snapshot.prepare(
            "SELECT symbol_name, file_path, confidence, is_exempt, exemption_reason,
                    evidence_sites, evidence_path, evidence_byte,
                    test_reachability, test_caller_count
             FROM generation_dead_symbols
             WHERE generation_id = ?1
             ORDER BY is_exempt, confidence DESC, file_path, symbol_name, ordinal",
        )?;
        let rows = stmt.query_map(params![gen], |row| {
            let reach: Option<String> = row.get(8)?;
            let callers: Option<i64> = row.get(9)?;
            Ok(DeadSymbolReport {
                symbol_name: row.get(0)?,
                file_path: row.get(1)?,
                confidence: row.get(2)?,
                is_exempt: row.get::<_, i64>(3)? != 0,
                exemption_reason: row.get(4)?,
                evidence: dead_evidence_from(row, 5)?,
                delta_status: None,
                test_reachability: reach
                    .as_deref()
                    .and_then(devmap_analyze::TestReachability::from_str_opt),
                test_caller_count: callers.and_then(|c| u32::try_from(c).ok()),
            })
        })?;
        rows.collect()
    }

    /// Rebuild clone candidates from the latest generation's symbol rows.
    ///
    /// Returns the candidates and the number of symbols with no signature. The
    /// second half is not decoration: `group_clones` needs it to report a
    /// denominator, and a caller that assumed zero would turn "most of this
    /// tree was never examined" into "this tree is clean".
    ///
    /// Reads every symbol row of one generation, through the generation's file
    /// rows to their payloads' symbols: a range scan of `payload_nodes` per
    /// file, in the order the symbols were written.
    pub fn latest_clone_candidates(&self) -> Result<(Vec<CloneCandidate>, usize)> {
        self.latest_clone_candidates_excluding(&std::collections::HashSet::new())
    }

    /// Rebuild clone candidates from the latest generation's symbol rows,
    /// skipping any file path in `excluded_paths` for both candidate emission
    /// and the `unsigned` denominator count.
    ///
    /// Used by `StackedStore::latest_clone_candidates` to exclude tombstoned
    /// and modified base files before adding delta extractions so deleted or
    /// edited files do not double-count `unsigned_symbols`.
    pub fn latest_clone_candidates_excluding(
        &self,
        excluded_paths: &std::collections::HashSet<&str>,
    ) -> Result<(Vec<CloneCandidate>, usize)> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok((Vec::new(), 0));
        };
        Self::clone_candidates_in(&snapshot, gen, excluded_paths)
    }

    /// Rebuild clone candidates from a caller-selected persisted `generation`.
    ///
    /// Returns `Ok(None)` when `generation` is not present in this store.
    pub fn clone_candidates_for_generation(
        &self,
        generation: u32,
    ) -> Result<Option<(Vec<CloneCandidate>, usize)>> {
        let conn = lock_conn(&self.conn)?;
        let Some(snapshot) = Self::generation_snapshot(&conn, generation)? else {
            return Ok(None);
        };
        Self::clone_candidates_in(&snapshot, generation, &std::collections::HashSet::new())
            .map(Some)
    }

    fn clone_candidates_in(
        snapshot: &Connection,
        gen: u32,
        excluded_paths: &std::collections::HashSet<&str>,
    ) -> Result<(Vec<CloneCandidate>, usize)> {
        let mut stmt = snapshot.prepare(
            "SELECT p.path, n.name, n.qualified_name, n.kind, n.span_start, n.span_end,
                    n.body_exact, n.body_structural, n.body_nodes, n.body_sketch
             FROM generations g
             JOIN file_rows r
               ON g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
             JOIN payload_nodes n ON n.payload_id = r.payload_id
             JOIN paths p ON p.id = r.file_id
             WHERE g.id = ?1
             ORDER BY r.row_id, n.ord_in_file",
        )?;
        let rows = stmt.query_map(params![gen], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, Option<i64>>(6)?,
                row.get::<_, Option<i64>>(7)?,
                row.get::<_, Option<i64>>(8)?,
                row.get::<_, Option<Vec<u8>>>(9)?,
            ))
        })?;

        let mut candidates = Vec::new();
        let mut unsigned = 0usize;
        for row in rows {
            let (path, name, qn, kind, start, end, exact, structural, nodes, sketch_blob) = row?;
            if excluded_paths.contains(path.as_str()) {
                continue;
            }
            // All three or none. A row missing any part carries no usable
            // signature, and half a signature must not be grouped on.
            let (Some(exact), Some(structural), Some(nodes)) = (exact, structural, nodes) else {
                unsigned += 1;
                continue;
            };
            // A kind this binary does not know cannot be grouped: the Type-2
            // rule is stated in terms of kinds, and applying it to an
            // uninterpretable one would be a guess.
            let Some(kind) = SymbolKind::from_persisted(&kind) else {
                unsigned += 1;
                continue;
            };
            let (span_start, span_end) = checked_span(&path, &name, start, end)?;
            candidates.push(CloneCandidate {
                repo: None,
                file_path: path,
                symbol_name: name,
                qualified_name: qn,
                span_start,
                span_end,
                kind,
                // Reverses the bit-preserving cast made on write.
                exact: exact as u64,
                structural: structural as u64,
                nodes: nodes.clamp(0, i64::from(u32::MAX)) as u32,
                sketch: decode_sketch(sketch_blob),
                is_block: false,
                block_kind: None,
            });
        }
        Ok((candidates, unsigned))
    }

    /// Reads every compound sub-function AST block signature of the latest
    /// generation from `payload_clone_blocks`. Available in read-only builds
    /// without the `parse` feature.
    pub fn latest_clone_block_candidates(&self) -> Result<Vec<CloneCandidate>> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(Vec::new());
        };
        Self::clone_block_candidates_in(&snapshot, gen)
    }

    /// Reads compound sub-function AST block signatures for a caller-selected
    /// persisted `generation`. Returns `Ok(None)` when `generation` is absent.
    pub fn clone_block_candidates_for_generation(
        &self,
        generation: u32,
    ) -> Result<Option<Vec<CloneCandidate>>> {
        let conn = lock_conn(&self.conn)?;
        let Some(snapshot) = Self::generation_snapshot(&conn, generation)? else {
            return Ok(None);
        };
        Self::clone_block_candidates_in(&snapshot, generation).map(Some)
    }

    fn clone_block_candidates_in(snapshot: &Connection, gen: u32) -> Result<Vec<CloneCandidate>> {
        let mut stmt = snapshot.prepare(
            "SELECT p.path, b.owner_name, b.owner_qualified_name, b.block_kind,
                    b.span_start, b.span_end, b.body_exact, b.body_structural,
                    b.body_nodes, b.body_sketch
             FROM generations g
             JOIN file_rows r
               ON g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
             JOIN payload_clone_blocks b ON b.payload_id = r.payload_id
             JOIN paths p ON p.id = r.file_id
             WHERE g.id = ?1
             ORDER BY r.row_id, b.ord_in_file",
        )?;
        let rows = stmt.query_map(params![gen], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, i64>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, Option<Vec<u8>>>(9)?,
            ))
        })?;

        let mut candidates = Vec::new();
        for row in rows {
            let (
                path,
                owner_name,
                owner_qn,
                block_kind,
                start,
                end,
                exact,
                structural,
                nodes,
                sketch_blob,
            ) = row?;
            let (span_start, span_end) = checked_span(&path, &owner_name, start, end)?;
            candidates.push(CloneCandidate {
                repo: None,
                file_path: path,
                symbol_name: owner_name,
                qualified_name: owner_qn,
                span_start,
                span_end,
                kind: SymbolKind::Function,
                exact: exact as u64,
                structural: structural as u64,
                nodes: nodes.clamp(0, i64::from(u32::MAX)) as u32,
                sketch: decode_sketch(sketch_blob),
                is_block: true,
                block_kind: Some(block_kind),
            });
        }
        Ok(candidates)
    }

    /// Read symbol spans, `body_nodes`, symbol kinds, and export flags from
    /// `payload_nodes` for the latest generation (schema v30, no migration).
    ///
    /// Symbols whose `body_nodes` is `NULL` are retained with `body_nodes: None`
    /// so file-level symbol/export counts and byte spans stay exact while
    /// callers can report explicit unmeasured-symbol denominators. The second
    /// tuple element counts rows whose persisted `kind` this binary does not
    /// recognize so they are still accounted for in the unmeasured denominator.
    pub fn latest_symbol_sizes(&self) -> Result<(Vec<SymbolSizeRecord>, usize)> {
        self.latest_symbol_sizes_excluding(&std::collections::HashSet::new())
    }

    /// Like [`Self::latest_symbol_sizes`], skipping every row whose `path` is
    /// in `excluded_paths` before counting unrecognized symbol kinds.
    ///
    /// Used by `StackedStore::latest_symbol_sizes` to exclude tombstoned and
    /// modified base files before adding delta symbols so deleted or edited
    /// files do not inflate `unmeasured_symbols`.
    pub fn latest_symbol_sizes_excluding(
        &self,
        excluded_paths: &std::collections::HashSet<&str>,
    ) -> Result<(Vec<SymbolSizeRecord>, usize)> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok((Vec::new(), 0));
        };
        let mut stmt = snapshot.prepare(
            "SELECT p.path, n.name, n.qualified_name, n.kind, n.span_start, n.span_end,
                    n.is_exported, n.body_nodes
             FROM generations g
             JOIN file_rows r
               ON g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
             JOIN payload_nodes n ON n.payload_id = r.payload_id
             JOIN paths p ON p.id = r.file_id
             WHERE g.id = ?1
               AND n.kind != 'File'
             ORDER BY r.row_id, n.ord_in_file",
        )?;
        let rows = stmt.query_map(params![gen], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                row.get::<_, Option<i64>>(7)?,
            ))
        })?;

        let mut records = Vec::new();
        let mut unrecognized = 0usize;
        for row in rows {
            let (path, name, qn, kind, start, end, is_exported, nodes) = row?;
            if excluded_paths.contains(path.as_str()) {
                continue;
            }
            let Some(kind) = SymbolKind::from_persisted(&kind) else {
                unrecognized += 1;
                continue;
            };
            if kind == SymbolKind::File {
                continue;
            }
            let (span_start, span_end) = checked_span(&path, &name, start, end)?;
            records.push(SymbolSizeRecord {
                file_path: path,
                symbol_name: name,
                qualified_name: qn,
                kind,
                span_start,
                span_end,
                is_exported: is_exported != 0,
                body_nodes: nodes.map(|v| v.clamp(0, i64::from(u32::MAX)) as u32),
            });
        }
        Ok((records, unrecognized))
    }

    /// Count dead-symbol rows whose persisted confidence is at least `min`
    /// in milliconfidence space, so `0.9` matches HIGH rows SQLite REAL
    /// cannot round-trip from `f32`.
    pub fn count_dead_at_least(&self, min: f32) -> Result<u32> {
        let min = checked_min_confidence(min)?;
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(0);
        };
        snapshot.query_row(
            "SELECT COUNT(*) FROM generation_dead_symbols
             WHERE generation_id = ?1
               AND CAST(ROUND(confidence * 1000) AS INTEGER)
                   >= CAST(ROUND(?2 * 1000) AS INTEGER)",
            params![gen, min],
            |row| row.get(0),
        )
    }

    pub(super) fn latest_generation_id_locked(conn: &Connection) -> Result<Option<u32>> {
        conn.query_row(
            "SELECT id FROM generations ORDER BY id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .optional()
    }

    /// The latest generation, and a read snapshot its rows are still in.
    ///
    /// Every reader here resolved "the latest generation" with one statement
    /// and then read that generation's rows with another. Those are two
    /// statements in SQLite's autocommit mode, which means **two snapshots**:
    /// `lock_conn` is a Rust mutex and serialises this process's own threads,
    /// it does not hold a database read. A second *process* — the daemon,
    /// which is designed to commit while clients query — could therefore
    /// commit and prune between them, and a reader that had pinned a
    /// now-deleted generation read zero rows out of it and returned them as
    /// the answer.
    ///
    /// Measured with a real second process committing and pruning in a loop
    /// against a store that always held twelve files, 20 s per run, release
    /// build:
    ///
    /// | retention | reads | false-empty answers |
    /// |---|---|---|
    /// | `prune(1)` | 182,781 | 31 (18 `search_page`, 6 `latest_edges_for_file`, 4 `latest_extractions`, 3 `all_symbols`) |
    /// | `prune(GENERATION_RETENTION)` | 192,970 | 1 (`latest_edges_for_file`) |
    ///
    /// Every one of those is a Class A failure and not merely a stale answer:
    /// `search_page` returned `total: 0, rows: []`, which is byte-identical to
    /// a query that ran and matched nothing, and an empty `callers_of` is read
    /// by `dev verify` as proof a symbol has no callers.
    ///
    /// A `DEFERRED` transaction takes its snapshot at its first statement,
    /// which is the generation lookup below, and holds it for every later read
    /// — so the generation a reader pins is still there, with its rows, for as
    /// long as it is reading. It takes no write lock and blocks no writer; the
    /// only thing it defers is WAL truncation, for the microseconds to
    /// milliseconds a read takes. Rolled back on drop, which for a read
    /// transaction is free.
    ///
    /// `None` means the store holds no generation at all, which is a different
    /// answer from a generation that matched nothing.
    pub(super) fn latest_snapshot(
        conn: &Connection,
    ) -> Result<Option<(rusqlite::Transaction<'_>, u32)>> {
        let snapshot = conn.unchecked_transaction()?;
        match Self::latest_generation_id_locked(&snapshot)? {
            Some(generation) => Ok(Some((snapshot, generation))),
            None => Ok(None),
        }
    }

    /// [`Self::latest_snapshot`] with the generation-read pause fired once the
    /// snapshot is taken, as [`Self::generation_snapshot`] fires it.
    ///
    /// Only for the readers whose snapshot a test must race: the corpus reads
    /// a stacked store pairs (`all_symbols_page`, `all_symbols_page_with_files`,
    /// `latest_scope_inputs`) and `latest_generation_paths`. `search_page` stays on the plain
    /// [`Self::latest_snapshot`] and never pauses; a test pins that.
    pub(super) fn latest_snapshot_paused(
        conn: &Connection,
    ) -> Result<Option<(rusqlite::Transaction<'_>, u32)>> {
        let pinned = Self::latest_snapshot(conn)?;
        if pinned.is_some() {
            super::fire_generation_read_pause();
        }
        Ok(pinned)
    }

    /// [`Self::latest_snapshot`] for a generation the caller already holds.
    ///
    /// `BEGIN DEFERRED`; the existence check is the transaction's first
    /// statement, so it is the snapshot every later read sees. A prune that
    /// commits afterwards, from another connection or process, is invisible to
    /// those reads: the reader gets the generation's rows as they were when the
    /// check passed, not an empty or partial answer from a store that has
    /// since lost it. `None` means the generation is not in this store in that
    /// snapshot (pruned or never written), which is a refusal and not an empty
    /// read. Rolled back on drop; takes no write lock.
    ///
    /// **Journal mode.** "Takes no write lock" and "a writer is not blocked"
    /// hold in WAL mode, where the snapshot is an end mark in the WAL and a
    /// writer commits beside it. In rollback-journal (`DELETE`) mode the same
    /// read transaction holds SQLite's SHARED lock until it drops, so a writer
    /// that wants to commit meanwhile waits out its `busy_timeout` and then
    /// gets `SQLITE_BUSY`. That mode is reachable only through
    /// [`Store::open_read_only`] on a file that is not already WAL:
    /// [`Store::open`] converts a store to WAL. The behaviour is documented
    /// rather than refused because a read-only open of a rollback-mode file is
    /// legitimate (a copied or archived index), the hold lasts one read, and
    /// the writer's refusal is bounded and honest; `atk6` in
    /// `tests/adversarial_store.rs` pins it.
    pub(super) fn generation_snapshot(
        conn: &Connection,
        generation: u32,
    ) -> Result<Option<rusqlite::Transaction<'_>>> {
        let snapshot = conn.unchecked_transaction()?;
        let present: bool = snapshot.query_row(
            "SELECT EXISTS(SELECT 1 FROM generations WHERE id = ?1)",
            params![generation],
            |row| row.get::<_, i64>(0).map(|found| found != 0),
        )?;
        if !present {
            return Ok(None);
        }
        super::fire_generation_read_pause();
        Ok(Some(snapshot))
    }

    /// Refuse a search whose index is not there, instead of reporting that the
    /// corpus does not contain the query.
    ///
    /// The full-text index lives in `nodes_fts`/`nodes_fts_map`, structures
    /// separate from `generation_nodes`, and the store already assumes they can
    /// be lost on their own: [`Store::repair_fts`] and `devmap repair --fts`
    /// exist for that state and nothing else. Nothing *detected* it. Measured
    /// on a store whose four symbol rows were intact and whose index rows had
    /// been removed:
    ///
    /// ```text
    /// all_symbols  = 4
    /// search_page  = Some(SearchPage { generation: 1, total: 0, rows: [] })
    /// status       = node_count 4, degraded_reason: None
    /// ```
    ///
    /// `total: 0, rows: []` is byte-identical to a healthy index that matched
    /// nothing, so every `search` against that store answered "this repository
    /// does not contain that symbol" — permanently, and without ever naming the
    /// one command that fixes it.
    ///
    /// **What this detects, and what it does not.** It answers "does this
    /// generation have any searchable row at all", not "is the index complete".
    /// A *partially* lost index is not caught: with half of one generation's
    /// postings deleted, search returned 10 of 40 symbols and reported the 10
    /// as the whole answer, and this check passes that store. Catching a
    /// partial loss means counting the generation's index rows against its
    /// symbol rows on every query, which is O(symbols) on a path that is
    /// otherwise a bounded FTS lookup. `status` makes that count instead, once
    /// per state of the store (`fts_health_locked`), and reports a partial loss there;
    /// `devmap repair --fts` rebuilds the index unconditionally and is the
    /// complete answer. This is the cheap one that turns the total loss from
    /// silence into a refusal at the moment a search would have hidden it.
    ///
    /// Called only when a search came back empty, so a query that matched
    /// nothing pays two `EXISTS` probes — both primary-key range lookups on
    /// `WITHOUT ROWID` tables — and a query that matched pays nothing.
    /// Read normalized architectural layers, subsystems, file membership, and
    /// cross-subsystem edges for the latest generation without reading
    /// `generations.analysis_json`.
    pub fn latest_architecture(&self) -> Result<Option<crate::architecture::StoredArchitecture>> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(None);
        };
        Ok(Some(Self::architecture_in(&snapshot, gen)?))
    }

    /// Read normalized architectural rows for a specific generation.
    pub fn architecture_for_generation(
        &self,
        gen: u32,
    ) -> Result<crate::architecture::StoredArchitecture> {
        let conn = lock_conn(&self.conn)?;
        Self::architecture_in(&conn, gen)
    }

    /// Read normalized architectural rows for one generation.
    pub(crate) fn architecture_in(
        snapshot: &Connection,
        gen: u32,
    ) -> Result<crate::architecture::StoredArchitecture> {
        use crate::architecture::{
            StoredArchitecture, StoredFileSubsystem, StoredLayer, StoredSubsystem,
            StoredSubsystemEdge,
        };

        let mut layer_stmt = snapshot.prepare(
            "SELECT layer_name, rank, subsystem_count, file_count
             FROM generation_layers
             WHERE generation_id = ?1
             ORDER BY rank, layer_name",
        )?;
        let layers: Vec<StoredLayer> = layer_stmt
            .query_map(params![gen], |row| {
                Ok(StoredLayer {
                    layer_name: row.get(0)?,
                    rank: row.get(1)?,
                    subsystem_count: row.get(2)?,
                    file_count: row.get(3)?,
                })
            })?
            .collect::<Result<_>>()?;

        let mut sub_stmt = snapshot.prepare(
            "SELECT subsystem_id, name, layer_name, parent_id, depth, summary,
                    cohesion_score, file_count, symbol_count, entry_points_json
             FROM generation_subsystems
             WHERE generation_id = ?1
             ORDER BY subsystem_id",
        )?;
        let subsystems: Vec<StoredSubsystem> = sub_stmt
            .query_map(params![gen], |row| {
                let ep_json: String = row.get(9)?;
                let entry_points: Vec<String> = serde_json::from_str(&ep_json).unwrap_or_default();
                Ok(StoredSubsystem {
                    subsystem_id: row.get(0)?,
                    name: row.get(1)?,
                    layer_name: row.get(2)?,
                    parent_id: row.get(3)?,
                    depth: row.get(4)?,
                    summary: row.get(5)?,
                    cohesion_score: row.get::<_, f64>(6)? as f32,
                    file_count: row.get(7)?,
                    symbol_count: row.get(8)?,
                    entry_points,
                })
            })?
            .collect::<Result<_>>()?;

        let mut file_stmt = snapshot.prepare(
            "SELECT p.path, gfs.subsystem_id, gfs.layer_name, gfs.is_entry_point
             FROM generation_file_subsystems gfs
             JOIN paths p ON p.id = gfs.file_id
             WHERE gfs.generation_id = ?1
             ORDER BY p.path",
        )?;
        let files: Vec<StoredFileSubsystem> = file_stmt
            .query_map(params![gen], |row| {
                Ok(StoredFileSubsystem {
                    file_path: row.get(0)?,
                    subsystem_id: row.get(1)?,
                    layer_name: row.get(2)?,
                    is_entry_point: row.get::<_, i64>(3)? != 0,
                })
            })?
            .collect::<Result<_>>()?;

        let mut edge_stmt = snapshot.prepare(
            "SELECT source_subsystem, target_subsystem, edge_count, sample_edges_json
             FROM generation_subsystem_edges
             WHERE generation_id = ?1
             ORDER BY edge_count DESC, source_subsystem, target_subsystem",
        )?;
        let edges: Vec<StoredSubsystemEdge> = edge_stmt
            .query_map(params![gen], |row| {
                let samples_json: String = row.get(3)?;
                let sample_edges: Vec<String> =
                    serde_json::from_str(&samples_json).unwrap_or_default();
                Ok(StoredSubsystemEdge {
                    source_subsystem: row.get(0)?,
                    target_subsystem: row.get(1)?,
                    edge_count: row.get(2)?,
                    sample_edges,
                })
            })?
            .collect::<Result<_>>()?;

        Ok(StoredArchitecture {
            generation_id: gen,
            layers,
            subsystems,
            files,
            edges,
        })
    }

    fn require_searchable_index(conn: &Connection, gen: u32) -> Result<()> {
        let has_symbols: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM generation_nodes WHERE generation_id = ?1)",
            params![gen],
            |row| row.get::<_, i64>(0).map(|found| found != 0),
        )?;
        // A generation that indexed no symbols has nothing for the index to
        // hold, so its empty answer is the truth rather than a missing check.
        if !has_symbols {
            return Ok(());
        }
        // Both halves of the desync fail here, and they fail differently: the
        // map can be lost while the postings survive (no row matches the
        // generation), and the postings can be lost while the map survives (the
        // rowid join finds nothing). One query covers both.
        let searchable: bool = conn.query_row(
            "SELECT EXISTS(
                SELECT 1
                  FROM generations g
                  JOIN file_rows r
                    ON g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
                  JOIN payload_nodes n ON n.payload_id = r.payload_id
                  JOIN nodes_fts f ON f.rowid = ((n.payload_id << 24) | n.ord_in_file)
                 WHERE g.id = ?1
             )",
            params![gen],
            |row| row.get::<_, i64>(0).map(|found| found != 0),
        )?;
        if searchable {
            return Ok(());
        }
        Err(refusal(format!(
            "generation {gen} has symbol rows but no full-text index rows, so \
             this search could not run and its empty result is not an answer \
             about the repository; rebuild the index with `devmap repair --fts`"
        )))
    }

    /// The latest generation's `(generation_id, repo_root, files)` without
    /// loading symbol rows or payloads — used by scoped `ask` to resolve
    /// [`SymbolScope`] before querying `ask_fts`.
    pub fn latest_generation_files(&self) -> Result<Option<(u32, Option<String>, IndexedFiles)>> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, generation)) = Self::latest_snapshot_paused(&conn)? else {
            return Ok(None);
        };
        let mut stmt = snapshot.prepare(
            "SELECT p.path, f.language
               FROM generation_files f
               JOIN paths p ON p.id = f.file_id
              WHERE f.generation_id = ?1
              ORDER BY p.path",
        )?;
        let files = stmt
            .query_map(params![generation], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<Result<Vec<(String, String)>>>()?;
        let repo_root = self.generation_repo_root_in(&snapshot, generation)?;
        Ok(Some((generation, repo_root, files)))
    }

    /// Lightweight per-generation kind summary used to validate requested kinds
    /// and populate `ScopeReport` counts without loading symbol rows.
    pub fn generation_kind_stats(
        &self,
        allowed_paths: Option<&std::collections::HashSet<String>>,
        allowed_kinds: Option<&std::collections::HashSet<String>>,
    ) -> Result<Option<GenerationKindStats>> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, generation)) = Self::latest_snapshot_paused(&conn)? else {
            return Ok(None);
        };
        let analysis = self.analysis_disclosure_in(&snapshot, generation)?;

        if let Some(paths) = allowed_paths {
            let mut stmt = snapshot.prepare(
                "SELECT p.path, n.kind, COUNT(*)
                   FROM generations g
                   JOIN file_rows r
                     ON g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
                   JOIN payload_nodes n ON n.payload_id = r.payload_id
                   JOIN paths p ON p.id = r.file_id
                  WHERE g.id = ?1
                  GROUP BY p.path, n.kind",
            )?;
            let mut present_kinds = BTreeSet::new();
            let mut total_symbols: u64 = 0;
            let mut scoped_symbols: u64 = 0;
            let mut total_files_set: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut scoped_files_set: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let rows = stmt.query_map(params![generation], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })?;
            for row in rows {
                let (path, kind, count) = row?;
                let c = u64::try_from(count).unwrap_or(0);
                total_symbols = total_symbols.saturating_add(c);
                total_files_set.insert(path.clone());
                if paths.contains(&path) {
                    present_kinds.insert(kind.clone());
                    if allowed_kinds.is_none_or(|kinds| kinds.contains(&kind)) {
                        scoped_symbols = scoped_symbols.saturating_add(c);
                        scoped_files_set.insert(path);
                    }
                }
            }
            return Ok(Some(GenerationKindStats {
                present_kinds,
                total_symbols: u32::try_from(total_symbols).unwrap_or(u32::MAX),
                total_symbol_files: u32::try_from(total_files_set.len()).unwrap_or(u32::MAX),
                scoped_symbols: u32::try_from(scoped_symbols).unwrap_or(u32::MAX),
                scoped_kind_files: u32::try_from(scoped_files_set.len()).unwrap_or(u32::MAX),
                analysis,
            }));
        }

        let mut stmt = snapshot.prepare(
            "SELECT n.kind, COUNT(*)
               FROM generations g
               JOIN file_rows r
                 ON g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
               JOIN payload_nodes n ON n.payload_id = r.payload_id
              WHERE g.id = ?1
              GROUP BY n.kind",
        )?;
        let mut present_kinds = BTreeSet::new();
        let mut total_symbols: u64 = 0;
        let mut scoped_symbols: u64 = 0;
        let rows = stmt.query_map(params![generation], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (kind, count) = row?;
            let c = u64::try_from(count).unwrap_or(0);
            total_symbols = total_symbols.saturating_add(c);
            if allowed_kinds.is_none_or(|kinds| kinds.contains(&kind)) {
                scoped_symbols = scoped_symbols.saturating_add(c);
            }
            present_kinds.insert(kind);
        }
        drop(stmt);

        let total_symbol_files: u32 =
            if analysis.as_ref().is_some_and(|d| d.total_files > 0) && allowed_kinds.is_some() {
                0
            } else {
                let count: i64 = snapshot.query_row(
                    "SELECT COUNT(DISTINCT r.file_id)
                   FROM generations g
                   JOIN file_rows r
                     ON g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
                   JOIN payload_nodes n ON n.payload_id = r.payload_id
                  WHERE g.id = ?1",
                    params![generation],
                    |row| row.get(0),
                )?;
                u32::try_from(count).unwrap_or(u32::MAX)
            };

        let scoped_kind_files: u32 = match allowed_kinds {
            None => total_symbol_files,
            Some(kinds) if kinds.is_empty() => 0,
            Some(kinds) => {
                let mut sorted: Vec<&str> = kinds.iter().map(String::as_str).collect();
                sorted.sort_unstable();
                let placeholders: Vec<String> = (0..sorted.len())
                    .map(|idx| format!("?{}", idx + 2))
                    .collect();
                let sql = format!(
                    "SELECT COUNT(DISTINCT r.file_id)
                       FROM generations g
                       JOIN file_rows r
                         ON g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
                       JOIN payload_nodes n ON n.payload_id = r.payload_id
                      WHERE g.id = ?1
                        AND n.kind IN ({})",
                    placeholders.join(", ")
                );
                let mut bind_params: Vec<Box<dyn ToSql>> = Vec::with_capacity(1 + sorted.len());
                bind_params.push(Box::new(i64::from(generation)));
                for kind in sorted {
                    bind_params.push(Box::new(kind.to_string()));
                }
                let count: i64 = snapshot.query_row(
                    &sql,
                    params_from_iter(bind_params.iter().map(|p| p.as_ref())),
                    |row| row.get(0),
                )?;
                u32::try_from(count).unwrap_or(u32::MAX)
            }
        };

        Ok(Some(GenerationKindStats {
            present_kinds,
            total_symbols: u32::try_from(total_symbols).unwrap_or(u32::MAX),
            total_symbol_files,
            scoped_symbols: u32::try_from(scoped_symbols).unwrap_or(u32::MAX),
            scoped_kind_files,
            analysis,
        }))
    }

    /// Per-`(path, kind)` symbol counts for the latest generation, used by
    /// `StackedQueryEngine` to compute merged kind stats without loading
    /// symbol rows or payloads.
    #[allow(clippy::type_complexity)]
    pub fn generation_path_kind_counts(
        &self,
    ) -> Result<Option<(Option<AnalysisDisclosure>, Vec<(String, String, u32)>)>> {
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, generation)) = Self::latest_snapshot_paused(&conn)? else {
            return Ok(None);
        };
        let analysis = self.analysis_disclosure_in(&snapshot, generation)?;
        let mut stmt = snapshot.prepare(
            "SELECT p.path, n.kind, COUNT(*)
               FROM generations g
               JOIN file_rows r
                 ON g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
               JOIN payload_nodes n ON n.payload_id = r.payload_id
               JOIN paths p ON p.id = r.file_id
              WHERE g.id = ?1
              GROUP BY p.path, n.kind",
        )?;
        let rows = stmt.query_map(params![generation], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                u32::try_from(row.get::<_, i64>(2)?).unwrap_or(u32::MAX),
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(Some((analysis, out)))
    }

    /// Seed `devmap ask` and semantic search candidates directly from `ask_fts`
    /// using SQLite BM25, bypassing full-corpus `file_payloads` deserialization
    /// and in-memory TF-IDF index construction.
    ///
    /// - `query_terms`: pre-tokenized terms to match (OR-ed in `ask_fts`).
    /// - `coverage_probe_terms`: stopword-filtered query terms whose corpus
    ///   presence is probed for `coverage_note`.
    /// - `limit`: maximum number of top-ranked candidates to return.
    /// - `opts`: path/kind filters, names-only mode, and BM25 stat collection.
    pub fn ask_fts_candidates(
        &self,
        query_terms: &[String],
        coverage_probe_terms: &[String],
        limit: usize,
        opts: AskFtsOptions<'_>,
    ) -> Result<Option<AskFtsPage>> {
        use crate::ask_fts::{
            bm25_score_columns_with_body, build_ask_match_query, build_ask_names_only_match_query,
            build_single_term_match_query, build_single_term_names_only_match_query,
            positive_bm25_score, ASK_FTS_BM25_WEIGHT_BODY, ASK_FTS_BM25_WEIGHT_DOCSTRING,
            ASK_FTS_BM25_WEIGHT_NAME, ASK_FTS_BM25_WEIGHT_QUALIFIED_NAME,
        };
        use std::collections::HashMap;

        let AskFtsOptions {
            allowed_paths,
            allowed_kinds,
            names_only,
            need_bm25_stats,
        } = opts;

        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, generation)) = Self::latest_snapshot_paused(&conn)? else {
            return Ok(None);
        };
        let repo_root = self.generation_repo_root_in(&snapshot, generation)?;
        let analysis = self.analysis_disclosure_in(&snapshot, generation)?;

        let (corpus_symbols, scoped_symbols) = if let Some(paths) = allowed_paths {
            let mut stmt = snapshot.prepare(
                "SELECT p.path, n.kind, COUNT(*)
                   FROM generations g
                   JOIN file_rows r
                     ON g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
                   JOIN payload_nodes n ON n.payload_id = r.payload_id
                   JOIN paths p ON p.id = r.file_id
                  WHERE g.id = ?1
                  GROUP BY p.path, n.kind",
            )?;
            let mut corpus: u64 = 0;
            let mut scoped: u64 = 0;
            let rows = stmt.query_map(params![generation], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            })?;
            for row in rows {
                let (path, kind, count) = row?;
                let c = u64::try_from(count).unwrap_or(0);
                corpus = corpus.saturating_add(c);
                if paths.contains(&path) && allowed_kinds.is_none_or(|kinds| kinds.contains(&kind))
                {
                    scoped = scoped.saturating_add(c);
                }
            }
            (
                u32::try_from(corpus).unwrap_or(u32::MAX),
                u32::try_from(scoped).unwrap_or(u32::MAX),
            )
        } else if let Some(kinds) = allowed_kinds {
            let mut stmt = snapshot.prepare(
                "SELECT n.kind, COUNT(*)
                   FROM generations g
                   JOIN file_rows r
                     ON g.id >= r.valid_from AND (r.valid_to IS NULL OR g.id < r.valid_to)
                   JOIN payload_nodes n ON n.payload_id = r.payload_id
                  WHERE g.id = ?1
                  GROUP BY n.kind",
            )?;
            let mut corpus: u64 = 0;
            let mut scoped: u64 = 0;
            let rows = stmt.query_map(params![generation], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?;
            for row in rows {
                let (kind, count) = row?;
                let c = u64::try_from(count).unwrap_or(0);
                corpus = corpus.saturating_add(c);
                if kinds.contains(&kind) {
                    scoped = scoped.saturating_add(c);
                }
            }
            (
                u32::try_from(corpus).unwrap_or(u32::MAX),
                u32::try_from(scoped).unwrap_or(u32::MAX),
            )
        } else {
            let symbols = self.generation_counts_locked(&snapshot, generation)?.0;
            let c = u32::try_from(symbols).unwrap_or(u32::MAX);
            (c, c)
        };

        if corpus_symbols == 0 || scoped_symbols == 0 || limit == 0 {
            return Ok(Some(AskFtsPage {
                generation,
                total_matches: 0,
                corpus_symbols,
                scoped_symbols,
                candidates: Vec::new(),
                repo_root,
                analysis,
                present_terms: BTreeSet::new(),
                doc_freqs: HashMap::new(),
                avg_doc_len: 12.0,
            }));
        }

        let match_query = if names_only {
            build_ask_names_only_match_query(query_terms)
        } else {
            build_ask_match_query(query_terms)
        };
        let Some(match_query) = match_query else {
            return Ok(Some(AskFtsPage {
                generation,
                total_matches: 0,
                corpus_symbols,
                scoped_symbols,
                candidates: Vec::new(),
                repo_root,
                analysis,
                present_terms: BTreeSet::new(),
                doc_freqs: HashMap::new(),
                avg_doc_len: 12.0,
            }));
        };

        let single_term_query = |term: &str| {
            if names_only {
                build_single_term_names_only_match_query(term)
            } else {
                build_single_term_match_query(term)
            }
        };

        let read = || -> Result<AskFtsPage> {
            let mut present_terms = BTreeSet::new();
            let mut doc_freqs: HashMap<String, f64> = HashMap::new();
            let mut avg_doc_len = 12.0f64;
            let use_body_fts = !names_only && Self::has_ask_body_fts(&snapshot)?;
            let body_match_query = if use_body_fts {
                build_ask_match_query(query_terms)
            } else {
                None
            };

            if let Some(paths) = allowed_paths {
                // Scoped path: stream matching ask_fts (and ask_body_fts when
                // enabled) rows in the generation, filter to `paths` (and
                // `allowed_kinds` if set), compute scoped document frequencies
                // so IDF reflects the scoped corpus, then score with BM25.
                let body_col_select = if use_body_fts {
                    "COALESCE(ask_body_fts.body, '')"
                } else {
                    "''"
                };
                let body_left_join = if use_body_fts {
                    "LEFT JOIN ask_body_fts ON ask_body_fts.rowid = ask_fts.rowid"
                } else {
                    ""
                };
                let mut stmt = snapshot.prepare(&format!(
                    "SELECT ask_fts.rowid, n.name, n.qualified_name, n.kind, p.path,
                            n.span_start, n.span_end, n.is_exported, fp.content_hash,
                            ask_fts.name, ask_fts.qualified_name, ask_fts.docstring,
                            {body_col_select}
                       FROM ask_fts
                       CROSS JOIN file_rows r
                         ON r.payload_id = {ASK_FTS_PAYLOAD_SQL}
                        AND ?1 >= r.valid_from
                        AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                       JOIN payload_nodes n
                         ON n.payload_id = {ASK_FTS_PAYLOAD_SQL}
                        AND n.ord_in_file = {ASK_FTS_ORD_SQL}
                       JOIN file_payloads fp ON fp.payload_id = r.payload_id
                       JOIN paths p ON p.id = r.file_id
                       {body_left_join}
                      WHERE ask_fts MATCH ?2
                      ORDER BY ask_fts.rowid ASC"
                ))?;

                let mut unique_query_terms: Vec<&str> =
                    query_terms.iter().map(String::as_str).collect();
                unique_query_terms.sort_unstable();
                unique_query_terms.dedup();
                let mut unique_probe_terms: Vec<&str> =
                    coverage_probe_terms.iter().map(String::as_str).collect();
                unique_probe_terms.sort_unstable();
                unique_probe_terms.dedup();

                let mut seen_rowids: HashSet<i64> = HashSet::new();
                let mut in_scope_rows: Vec<(StoredSymbol, String, String, String, String)> =
                    Vec::new();
                let mut total_matches: u32 = 0;
                let mut total_tokens: u64 = 0;
                let retain_cap = limit.saturating_mul(8).max(4096);

                let mut ingest_row = |rowid: i64,
                                      symbol: StoredSymbol,
                                      name_tokens: String,
                                      qualified_name_tokens: String,
                                      docstring_tokens: String,
                                      body_tokens: String| {
                    if !seen_rowids.insert(rowid) {
                        return;
                    }
                    total_matches = total_matches.saturating_add(1);
                    let mut doc_term_set: HashSet<&str> = HashSet::new();
                    for col in [
                        &name_tokens,
                        &qualified_name_tokens,
                        &docstring_tokens,
                        &body_tokens,
                    ] {
                        for tok in col.split_whitespace() {
                            total_tokens = total_tokens.saturating_add(1);
                            doc_term_set.insert(tok);
                        }
                    }
                    for &term in &unique_query_terms {
                        if doc_term_set.contains(term) {
                            *doc_freqs.entry(term.to_string()).or_insert(0.0) += 1.0;
                        }
                    }
                    for &term in &unique_probe_terms {
                        if doc_term_set.contains(term) {
                            present_terms.insert(term.to_string());
                        }
                    }
                    if in_scope_rows.len() < retain_cap {
                        in_scope_rows.push((
                            symbol,
                            name_tokens,
                            qualified_name_tokens,
                            docstring_tokens,
                            body_tokens,
                        ));
                    }
                };

                let mut rows = stmt.query(params![generation, match_query])?;
                while let Some(row) = rows.next()? {
                    let path: String = row.get(4)?;
                    if !paths.contains(&path) {
                        continue;
                    }
                    let kind: String = row.get(3)?;
                    if let Some(kinds) = allowed_kinds {
                        if !kinds.contains(&kind) {
                            continue;
                        }
                    }
                    let rowid: i64 = row.get(0)?;
                    let name: String = row.get(1)?;
                    let (span_start, span_end) =
                        checked_span(&path, &name, row.get(5)?, row.get(6)?)?;
                    let symbol = StoredSymbol {
                        name,
                        qualified_name: row.get(2)?,
                        kind,
                        path,
                        span_start,
                        span_end,
                        is_exported: row.get::<_, i64>(7)? != 0,
                        content_hash: row.get::<_, i64>(8)? as u64,
                    };
                    let name_tokens: String = row.get(9)?;
                    let qualified_name_tokens: String = row.get(10)?;
                    let docstring_tokens: String = if names_only {
                        String::new()
                    } else {
                        row.get(11)?
                    };
                    let body_tokens: String = if use_body_fts {
                        row.get(12)?
                    } else {
                        String::new()
                    };
                    ingest_row(
                        rowid,
                        symbol,
                        name_tokens,
                        qualified_name_tokens,
                        docstring_tokens,
                        body_tokens,
                    );
                }
                drop(rows);
                drop(stmt);

                if let Some(ref body_q) = body_match_query {
                    let mut body_stmt = snapshot.prepare(&format!(
                        "SELECT ask_body_fts.rowid, n.name, n.qualified_name, n.kind, p.path,
                                n.span_start, n.span_end, n.is_exported, fp.content_hash,
                                COALESCE(ask_fts.name, ''),
                                COALESCE(ask_fts.qualified_name, ''),
                                COALESCE(ask_fts.docstring, ''),
                                ask_body_fts.body
                           FROM ask_body_fts
                           CROSS JOIN file_rows r
                             ON r.payload_id = {ASK_BODY_FTS_PAYLOAD_SQL}
                            AND ?1 >= r.valid_from
                            AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                           JOIN payload_nodes n
                             ON n.payload_id = {ASK_BODY_FTS_PAYLOAD_SQL}
                            AND n.ord_in_file = {ASK_BODY_FTS_ORD_SQL}
                           JOIN file_payloads fp ON fp.payload_id = r.payload_id
                           JOIN paths p ON p.id = r.file_id
                           LEFT JOIN ask_fts ON ask_fts.rowid = ask_body_fts.rowid
                          WHERE ask_body_fts MATCH ?2
                          ORDER BY ask_body_fts.rowid ASC"
                    ))?;
                    let mut body_rows = body_stmt.query(params![generation, body_q])?;
                    while let Some(row) = body_rows.next()? {
                        let path: String = row.get(4)?;
                        if !paths.contains(&path) {
                            continue;
                        }
                        let kind: String = row.get(3)?;
                        if let Some(kinds) = allowed_kinds {
                            if !kinds.contains(&kind) {
                                continue;
                            }
                        }
                        let rowid: i64 = row.get(0)?;
                        let name: String = row.get(1)?;
                        let (span_start, span_end) =
                            checked_span(&path, &name, row.get(5)?, row.get(6)?)?;
                        let symbol = StoredSymbol {
                            name,
                            qualified_name: row.get(2)?,
                            kind,
                            path,
                            span_start,
                            span_end,
                            is_exported: row.get::<_, i64>(7)? != 0,
                            content_hash: row.get::<_, i64>(8)? as u64,
                        };
                        ingest_row(
                            rowid,
                            symbol,
                            row.get(9)?,
                            row.get(10)?,
                            row.get(11)?,
                            row.get(12)?,
                        );
                    }
                }

                if total_matches > 0 {
                    avg_doc_len = (total_tokens as f64 / f64::from(total_matches)).max(1.0);
                }

                // Probe any coverage term not already found in the query-matched rows.
                if let Some(kinds) = allowed_kinds {
                    let mut probe_stmt = snapshot.prepare(&format!(
                        "SELECT p.path, n.kind
                           FROM ask_fts
                           CROSS JOIN file_rows r
                             ON r.payload_id = {ASK_FTS_PAYLOAD_SQL}
                            AND ?1 >= r.valid_from
                            AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                           JOIN payload_nodes n
                             ON n.payload_id = {ASK_FTS_PAYLOAD_SQL}
                            AND n.ord_in_file = {ASK_FTS_ORD_SQL}
                           JOIN paths p ON p.id = r.file_id
                          WHERE ask_fts MATCH ?2"
                    ))?;
                    let mut body_probe_stmt = if use_body_fts {
                        Some(snapshot.prepare(&format!(
                            "SELECT p.path, n.kind
                               FROM ask_body_fts
                               CROSS JOIN file_rows r
                                 ON r.payload_id = {ASK_BODY_FTS_PAYLOAD_SQL}
                                AND ?1 >= r.valid_from
                                AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                               JOIN payload_nodes n
                                 ON n.payload_id = {ASK_BODY_FTS_PAYLOAD_SQL}
                                AND n.ord_in_file = {ASK_BODY_FTS_ORD_SQL}
                               JOIN paths p ON p.id = r.file_id
                              WHERE ask_body_fts MATCH ?2"
                        ))?)
                    } else {
                        None
                    };
                    for &term in &unique_probe_terms {
                        if present_terms.contains(term) {
                            continue;
                        }
                        if let Some(single_q) = single_term_query(term) {
                            let mut probe_rows = probe_stmt.query(params![generation, single_q])?;
                            while let Some(prow) = probe_rows.next()? {
                                let p: String = prow.get(0)?;
                                let k: String = prow.get(1)?;
                                if paths.contains(&p) && kinds.contains(&k) {
                                    present_terms.insert(term.to_string());
                                    break;
                                }
                            }
                        }
                        if !present_terms.contains(term) {
                            if let (Some(ref mut bstmt), Some(single_q)) =
                                (&mut body_probe_stmt, build_single_term_match_query(term))
                            {
                                let mut probe_rows = bstmt.query(params![generation, single_q])?;
                                while let Some(prow) = probe_rows.next()? {
                                    let p: String = prow.get(0)?;
                                    let k: String = prow.get(1)?;
                                    if paths.contains(&p) && kinds.contains(&k) {
                                        present_terms.insert(term.to_string());
                                        break;
                                    }
                                }
                            }
                        }
                    }
                } else {
                    let mut probe_stmt = snapshot.prepare(&format!(
                        "SELECT p.path
                           FROM ask_fts
                           CROSS JOIN file_rows r
                             ON r.payload_id = {ASK_FTS_PAYLOAD_SQL}
                            AND ?1 >= r.valid_from
                            AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                           JOIN paths p ON p.id = r.file_id
                          WHERE ask_fts MATCH ?2"
                    ))?;
                    let mut body_probe_stmt = if use_body_fts {
                        Some(snapshot.prepare(&format!(
                            "SELECT p.path
                               FROM ask_body_fts
                               CROSS JOIN file_rows r
                                 ON r.payload_id = {ASK_BODY_FTS_PAYLOAD_SQL}
                                AND ?1 >= r.valid_from
                                AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                               JOIN paths p ON p.id = r.file_id
                              WHERE ask_body_fts MATCH ?2"
                        ))?)
                    } else {
                        None
                    };
                    for &term in &unique_probe_terms {
                        if present_terms.contains(term) {
                            continue;
                        }
                        if let Some(single_q) = single_term_query(term) {
                            let mut probe_rows = probe_stmt.query(params![generation, single_q])?;
                            while let Some(prow) = probe_rows.next()? {
                                let p: String = prow.get(0)?;
                                if paths.contains(&p) {
                                    present_terms.insert(term.to_string());
                                    break;
                                }
                            }
                        }
                        if !present_terms.contains(term) {
                            if let (Some(ref mut bstmt), Some(single_q)) =
                                (&mut body_probe_stmt, build_single_term_match_query(term))
                            {
                                let mut probe_rows = bstmt.query(params![generation, single_q])?;
                                while let Some(prow) = probe_rows.next()? {
                                    let p: String = prow.get(0)?;
                                    if paths.contains(&p) {
                                        present_terms.insert(term.to_string());
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }

                let mut candidates: Vec<AskFtsCandidate> = in_scope_rows
                    .into_iter()
                    .map(
                        |(
                            symbol,
                            name_tokens,
                            qualified_name_tokens,
                            docstring_tokens,
                            body_tokens,
                        )| {
                            let score = bm25_score_columns_with_body(
                                query_terms,
                                &name_tokens,
                                &qualified_name_tokens,
                                &docstring_tokens,
                                &body_tokens,
                                f64::from(scoped_symbols),
                                avg_doc_len,
                                &doc_freqs,
                                names_only,
                            );
                            AskFtsCandidate {
                                symbol,
                                score,
                                name_tokens,
                                qualified_name_tokens,
                                docstring_tokens,
                                body_tokens,
                            }
                        },
                    )
                    .filter(|c| c.score > 0.0)
                    .collect();

                candidates.sort_by(|a, b| {
                    b.score
                        .partial_cmp(&a.score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                        .then_with(|| a.symbol.path.cmp(&b.symbol.path))
                        .then_with(|| a.symbol.qualified_name.cmp(&b.symbol.qualified_name))
                });
                if candidates.len() > limit {
                    candidates.truncate(limit);
                }

                return Ok(AskFtsPage {
                    generation,
                    total_matches,
                    corpus_symbols,
                    scoped_symbols,
                    candidates,
                    repo_root,
                    analysis,
                    present_terms,
                    doc_freqs,
                    avg_doc_len,
                });
            }

            // Unscoped path: let SQLite FTS5 evaluate `bm25()` on `ask_fts`
            // (name=2.0, qualified_name=1.0, docstring=1.0) and, when not in
            // names-only mode, `ask_body_fts` (body=0.5), then merge by rowid
            // so symbol-name matches stay above noisy body-only matches.
            let sorted_kinds: Option<Vec<&str>> = allowed_kinds.map(|kinds| {
                let mut list: Vec<&str> = kinds.iter().map(String::as_str).collect();
                list.sort_unstable();
                list
            });
            let kind_clause_from = |start_idx: usize| -> String {
                match sorted_kinds.as_ref() {
                    Some(list) if !list.is_empty() => {
                        let ph: Vec<String> = (0..list.len())
                            .map(|i| format!("?{}", start_idx + i))
                            .collect();
                        format!(" AND n.kind IN ({})", ph.join(", "))
                    }
                    _ => String::new(),
                }
            };
            let kind_join = if sorted_kinds.is_some() {
                format!(
                    " JOIN payload_nodes n
                         ON n.payload_id = {ASK_FTS_PAYLOAD_SQL}
                        AND n.ord_in_file = {ASK_FTS_ORD_SQL}"
                )
            } else {
                String::new()
            };
            let body_kind_join = if sorted_kinds.is_some() {
                format!(
                    " JOIN payload_nodes n
                         ON n.payload_id = {ASK_BODY_FTS_PAYLOAD_SQL}
                        AND n.ord_in_file = {ASK_BODY_FTS_ORD_SQL}"
                )
            } else {
                String::new()
            };

            let doc_weight = if names_only {
                0.0
            } else {
                ASK_FTS_BM25_WEIGHT_DOCSTRING
            };
            let main_kind_clause = kind_clause_from(7);
            let body_col_select = if use_body_fts {
                "COALESCE(ask_body_fts.body, '')"
            } else {
                "''"
            };
            let body_left_join = if use_body_fts {
                "LEFT JOIN ask_body_fts ON ask_body_fts.rowid = ask_fts.rowid"
            } else {
                ""
            };
            let mut stmt = snapshot.prepare(&format!(
                "SELECT ask_fts.rowid, n.name, n.qualified_name, n.kind, p.path,
                        n.span_start, n.span_end, n.is_exported, fp.content_hash,
                        bm25(ask_fts, ?3, ?4, ?5) AS rank,
                        ask_fts.name, ask_fts.qualified_name, ask_fts.docstring,
                        {body_col_select}
                   FROM ask_fts
                   CROSS JOIN file_rows r
                     ON r.payload_id = {ASK_FTS_PAYLOAD_SQL}
                    AND ?1 >= r.valid_from
                    AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                   JOIN payload_nodes n
                     ON n.payload_id = {ASK_FTS_PAYLOAD_SQL}
                    AND n.ord_in_file = {ASK_FTS_ORD_SQL}
                   JOIN file_payloads fp ON fp.payload_id = r.payload_id
                   JOIN paths p ON p.id = r.file_id
                   {body_left_join}
                  WHERE ask_fts MATCH ?2{main_kind_clause}
                  ORDER BY rank ASC, ask_fts.rowid ASC
                  LIMIT ?6"
            ))?;
            let mut main_params: Vec<Box<dyn ToSql>> = vec![
                Box::new(i64::from(generation)),
                Box::new(match_query.clone()),
                Box::new(ASK_FTS_BM25_WEIGHT_NAME),
                Box::new(ASK_FTS_BM25_WEIGHT_QUALIFIED_NAME),
                Box::new(doc_weight),
                Box::new(sqlite_limit(limit)),
            ];
            if let Some(ref list) = sorted_kinds {
                for &k in list {
                    main_params.push(Box::new(k.to_string()));
                }
            }
            let rows = stmt.query_map(
                params_from_iter(main_params.iter().map(|p| p.as_ref())),
                |row| {
                    let rowid: i64 = row.get(0)?;
                    let name: String = row.get(1)?;
                    let path: String = row.get(4)?;
                    let (span_start, span_end) =
                        checked_span(&path, &name, row.get(5)?, row.get(6)?)?;
                    let raw_bm25: f64 = row.get(9)?;
                    Ok((
                        rowid,
                        AskFtsCandidate {
                            symbol: StoredSymbol {
                                name,
                                qualified_name: row.get(2)?,
                                kind: row.get(3)?,
                                path,
                                span_start,
                                span_end,
                                is_exported: row.get::<_, i64>(7)? != 0,
                                content_hash: row.get::<_, i64>(8)? as u64,
                            },
                            score: positive_bm25_score(raw_bm25),
                            name_tokens: row.get(10)?,
                            qualified_name_tokens: row.get(11)?,
                            docstring_tokens: if names_only {
                                String::new()
                            } else {
                                row.get(12)?
                            },
                            body_tokens: if use_body_fts {
                                row.get(13)?
                            } else {
                                String::new()
                            },
                        },
                    ))
                },
            )?;
            let mut by_rowid: HashMap<i64, AskFtsCandidate> = HashMap::new();
            let mut ask_fts_hit_count: usize = 0;
            for r in rows {
                let (rowid, cand) = r?;
                ask_fts_hit_count += 1;
                by_rowid.insert(rowid, cand);
            }
            drop(stmt);

            let mut body_fts_hit_count: usize = 0;
            if let Some(ref body_q) = body_match_query {
                let body_kind_clause = kind_clause_from(5);
                let mut body_stmt = snapshot.prepare(&format!(
                    "SELECT ask_body_fts.rowid, n.name, n.qualified_name, n.kind, p.path,
                            n.span_start, n.span_end, n.is_exported, fp.content_hash,
                            bm25(ask_body_fts, ?3) AS rank,
                            COALESCE(ask_fts.name, ''),
                            COALESCE(ask_fts.qualified_name, ''),
                            COALESCE(ask_fts.docstring, ''),
                            ask_body_fts.body
                       FROM ask_body_fts
                       CROSS JOIN file_rows r
                         ON r.payload_id = {ASK_BODY_FTS_PAYLOAD_SQL}
                        AND ?1 >= r.valid_from
                        AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                       JOIN payload_nodes n
                         ON n.payload_id = {ASK_BODY_FTS_PAYLOAD_SQL}
                        AND n.ord_in_file = {ASK_BODY_FTS_ORD_SQL}
                       JOIN file_payloads fp ON fp.payload_id = r.payload_id
                       JOIN paths p ON p.id = r.file_id
                       LEFT JOIN ask_fts ON ask_fts.rowid = ask_body_fts.rowid
                      WHERE ask_body_fts MATCH ?2{body_kind_clause}
                      ORDER BY rank ASC, ask_body_fts.rowid ASC
                      LIMIT ?4"
                ))?;
                let mut body_params: Vec<Box<dyn ToSql>> = vec![
                    Box::new(i64::from(generation)),
                    Box::new(body_q.clone()),
                    Box::new(ASK_FTS_BM25_WEIGHT_BODY),
                    Box::new(sqlite_limit(limit)),
                ];
                if let Some(ref list) = sorted_kinds {
                    for &k in list {
                        body_params.push(Box::new(k.to_string()));
                    }
                }
                let body_rows = body_stmt.query_map(
                    params_from_iter(body_params.iter().map(|p| p.as_ref())),
                    |row| {
                        let rowid: i64 = row.get(0)?;
                        let name: String = row.get(1)?;
                        let path: String = row.get(4)?;
                        let (span_start, span_end) =
                            checked_span(&path, &name, row.get(5)?, row.get(6)?)?;
                        let raw_bm25: f64 = row.get(9)?;
                        Ok((
                            rowid,
                            AskFtsCandidate {
                                symbol: StoredSymbol {
                                    name,
                                    qualified_name: row.get(2)?,
                                    kind: row.get(3)?,
                                    path,
                                    span_start,
                                    span_end,
                                    is_exported: row.get::<_, i64>(7)? != 0,
                                    content_hash: row.get::<_, i64>(8)? as u64,
                                },
                                score: positive_bm25_score(raw_bm25),
                                name_tokens: row.get(10)?,
                                qualified_name_tokens: row.get(11)?,
                                docstring_tokens: row.get(12)?,
                                body_tokens: row.get(13)?,
                            },
                        ))
                    },
                )?;
                for r in body_rows {
                    let (rowid, cand) = r?;
                    body_fts_hit_count += 1;
                    if let Some(existing) = by_rowid.get_mut(&rowid) {
                        existing.score += cand.score;
                        if existing.body_tokens.is_empty() {
                            existing.body_tokens = cand.body_tokens;
                        }
                    } else {
                        by_rowid.insert(rowid, cand);
                    }
                }
            }

            // The rowid last: the rows come out of a hash map, and two
            // definitions of one name in one file tie on everything else.
            let mut ranked: Vec<(i64, AskFtsCandidate)> = by_rowid.into_iter().collect();
            ranked.sort_unstable_by(|(a_rowid, a), (b_rowid, b)| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.symbol.path.cmp(&b.symbol.path))
                    .then_with(|| a.symbol.qualified_name.cmp(&b.symbol.qualified_name))
                    .then_with(|| a_rowid.cmp(b_rowid))
            });
            let mut candidates: Vec<AskFtsCandidate> =
                ranked.into_iter().map(|(_, candidate)| candidate).collect();
            let merged_count = candidates.len();
            if candidates.len() > limit {
                candidates.truncate(limit);
            }

            let mut token_sum: u64 = 0;
            for c in &candidates {
                let doc_count = if names_only {
                    0
                } else {
                    c.docstring_tokens.split_whitespace().count()
                };
                let body_count = if use_body_fts {
                    c.body_tokens.split_whitespace().count()
                } else {
                    0
                };
                token_sum = token_sum.saturating_add(
                    (c.name_tokens.split_whitespace().count()
                        + c.qualified_name_tokens.split_whitespace().count()
                        + doc_count
                        + body_count) as u64,
                );
            }
            if !candidates.is_empty() {
                avg_doc_len = (token_sum as f64 / candidates.len() as f64).max(1.0);
            }

            let aux_kind_clause = kind_clause_from(3);
            let total_matches = if ask_fts_hit_count < limit && body_fts_hit_count < limit {
                u32::try_from(merged_count).unwrap_or(u32::MAX)
            } else {
                let mut count_params: Vec<Box<dyn ToSql>> = vec![
                    Box::new(i64::from(generation)),
                    Box::new(match_query.clone()),
                ];
                if let Some(ref list) = sorted_kinds {
                    for &k in list {
                        count_params.push(Box::new(k.to_string()));
                    }
                }
                let ask_count: i64 = snapshot.query_row(
                    &format!(
                        "SELECT COUNT(*)
                           FROM ask_fts
                           CROSS JOIN file_rows r
                             ON r.payload_id = {ASK_FTS_PAYLOAD_SQL}
                            AND ?1 >= r.valid_from
                            AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                          {kind_join}
                          WHERE ask_fts MATCH ?2{aux_kind_clause}"
                    ),
                    params_from_iter(count_params.iter().map(|p| p.as_ref())),
                    |row| row.get(0),
                )?;
                let body_count: i64 = if let Some(ref body_q) = body_match_query {
                    let mut bcount_params: Vec<Box<dyn ToSql>> =
                        vec![Box::new(i64::from(generation)), Box::new(body_q.clone())];
                    if let Some(ref list) = sorted_kinds {
                        for &k in list {
                            bcount_params.push(Box::new(k.to_string()));
                        }
                    }
                    snapshot.query_row(
                        &format!(
                            "SELECT COUNT(*)
                               FROM ask_body_fts
                               CROSS JOIN file_rows r
                                 ON r.payload_id = {ASK_BODY_FTS_PAYLOAD_SQL}
                                AND ?1 >= r.valid_from
                                AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                              {body_kind_join}
                              WHERE ask_body_fts MATCH ?2{aux_kind_clause}"
                        ),
                        params_from_iter(bcount_params.iter().map(|p| p.as_ref())),
                        |row| row.get(0),
                    )?
                } else {
                    0
                };
                u32::try_from(ask_count.max(body_count).max(merged_count as i64))
                    .unwrap_or(u32::MAX)
            };

            // Fast term-presence probes for `coverage_note`.
            let mut probe_stmt = snapshot.prepare(&format!(
                "SELECT 1
                   FROM ask_fts
                   CROSS JOIN file_rows r
                     ON r.payload_id = {ASK_FTS_PAYLOAD_SQL}
                    AND ?1 >= r.valid_from
                    AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                  {kind_join}
                  WHERE ask_fts MATCH ?2{aux_kind_clause}
                  LIMIT 1"
            ))?;
            let mut body_probe_stmt = if use_body_fts {
                Some(snapshot.prepare(&format!(
                    "SELECT 1
                       FROM ask_body_fts
                       CROSS JOIN file_rows r
                         ON r.payload_id = {ASK_BODY_FTS_PAYLOAD_SQL}
                        AND ?1 >= r.valid_from
                        AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                      {body_kind_join}
                      WHERE ask_body_fts MATCH ?2{aux_kind_clause}
                      LIMIT 1"
                ))?)
            } else {
                None
            };
            let mut seen_probes = BTreeSet::new();
            for term in coverage_probe_terms {
                if !seen_probes.insert(term.as_str()) {
                    continue;
                }
                if let Some(single_q) = single_term_query(term) {
                    let mut probe_params: Vec<Box<dyn ToSql>> =
                        vec![Box::new(i64::from(generation)), Box::new(single_q)];
                    if let Some(ref list) = sorted_kinds {
                        for &k in list {
                            probe_params.push(Box::new(k.to_string()));
                        }
                    }
                    let found: Option<i64> = probe_stmt
                        .query_row(
                            params_from_iter(probe_params.iter().map(|p| p.as_ref())),
                            |row| row.get(0),
                        )
                        .optional()?;
                    if found.is_some() {
                        present_terms.insert(term.clone());
                        continue;
                    }
                }
                if let (Some(ref mut bstmt), Some(single_q)) =
                    (&mut body_probe_stmt, build_single_term_match_query(term))
                {
                    let mut probe_params: Vec<Box<dyn ToSql>> =
                        vec![Box::new(i64::from(generation)), Box::new(single_q)];
                    if let Some(ref list) = sorted_kinds {
                        for &k in list {
                            probe_params.push(Box::new(k.to_string()));
                        }
                    }
                    let found: Option<i64> = bstmt
                        .query_row(
                            params_from_iter(probe_params.iter().map(|p| p.as_ref())),
                            |row| row.get(0),
                        )
                        .optional()?;
                    if found.is_some() {
                        present_terms.insert(term.clone());
                    }
                }
            }
            drop(probe_stmt);
            drop(body_probe_stmt);

            if need_bm25_stats {
                let mut df_stmt = snapshot.prepare(&format!(
                    "SELECT COUNT(*)
                       FROM ask_fts
                       CROSS JOIN file_rows r
                         ON r.payload_id = {ASK_FTS_PAYLOAD_SQL}
                        AND ?1 >= r.valid_from
                        AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                      {kind_join}
                      WHERE ask_fts MATCH ?2{aux_kind_clause}"
                ))?;
                let mut body_df_stmt = if use_body_fts {
                    Some(snapshot.prepare(&format!(
                        "SELECT COUNT(*)
                           FROM ask_body_fts
                           CROSS JOIN file_rows r
                             ON r.payload_id = {ASK_BODY_FTS_PAYLOAD_SQL}
                            AND ?1 >= r.valid_from
                            AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                          {body_kind_join}
                          WHERE ask_body_fts MATCH ?2{aux_kind_clause}"
                    ))?)
                } else {
                    None
                };
                let mut seen_df = BTreeSet::new();
                for term in query_terms {
                    if !seen_df.insert(term.as_str()) {
                        continue;
                    }
                    let mut df_total: i64 = 0;
                    if let Some(single_q) = single_term_query(term) {
                        let mut df_params: Vec<Box<dyn ToSql>> =
                            vec![Box::new(i64::from(generation)), Box::new(single_q)];
                        if let Some(ref list) = sorted_kinds {
                            for &k in list {
                                df_params.push(Box::new(k.to_string()));
                            }
                        }
                        df_total = df_stmt.query_row(
                            params_from_iter(df_params.iter().map(|p| p.as_ref())),
                            |row| row.get(0),
                        )?;
                    }
                    if let (Some(ref mut bstmt), Some(single_q)) =
                        (&mut body_df_stmt, build_single_term_match_query(term))
                    {
                        let mut df_params: Vec<Box<dyn ToSql>> =
                            vec![Box::new(i64::from(generation)), Box::new(single_q)];
                        if let Some(ref list) = sorted_kinds {
                            for &k in list {
                                df_params.push(Box::new(k.to_string()));
                            }
                        }
                        let body_df: i64 = bstmt.query_row(
                            params_from_iter(df_params.iter().map(|p| p.as_ref())),
                            |row| row.get(0),
                        )?;
                        df_total = df_total.max(body_df);
                    }
                    doc_freqs.insert(term.clone(), (df_total as f64).max(0.0));
                }
            }

            Ok(AskFtsPage {
                generation,
                total_matches,
                corpus_symbols,
                scoped_symbols,
                candidates,
                repo_root,
                analysis,
                present_terms,
                doc_freqs,
                avg_doc_len,
            })
        };

        read()
            .map_err(|error| Self::fts_verdict(&snapshot, error))
            .map(Some)
    }

    /// Look up `StoredSymbol` rows in a specific `generation` whose
    /// `qualified_name` is in `qualified_names`. Used to materialize promoted
    /// non-seed neighbors discovered by bidirectional PPR in `devmap ask`.
    pub fn symbols_by_qualified_names_in_generation(
        &self,
        generation: u32,
        qualified_names: &[String],
    ) -> Result<Vec<StoredSymbol>> {
        if qualified_names.is_empty() {
            return Ok(Vec::new());
        }
        let conn = lock_conn(&self.conn)?;
        let mut out: Vec<StoredSymbol> = Vec::new();
        // Chunk `IN (...)` to stay well below SQLite's bind parameter limit.
        const CHUNK: usize = 200;
        for chunk in qualified_names.chunks(CHUNK) {
            let placeholders: String = (0..chunk.len())
                .map(|i| format!("?{}", i + 2))
                .collect::<Vec<_>>()
                .join(", ");
            let sql = format!(
                "SELECT n.name, n.qualified_name, n.kind, p.path,
                        n.span_start, n.span_end, n.is_exported, fp.content_hash
                   FROM file_rows r
                   JOIN payload_nodes n ON n.payload_id = r.payload_id
                   JOIN file_payloads fp ON fp.payload_id = r.payload_id
                   JOIN paths p ON p.id = r.file_id
                  WHERE r.valid_from <= ?1
                    AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                    AND n.qualified_name IN ({placeholders})
                  ORDER BY p.path ASC, n.qualified_name ASC, n.span_start ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut bind: Vec<Box<dyn ToSql>> = Vec::with_capacity(chunk.len() + 1);
            bind.push(Box::new(i64::from(generation)));
            for q in chunk {
                bind.push(Box::new(q.clone()));
            }
            let rows =
                stmt.query_map(params_from_iter(bind.iter().map(|p| p.as_ref())), |row| {
                    let name: String = row.get(0)?;
                    let path: String = row.get(3)?;
                    let (span_start, span_end) =
                        checked_span(&path, &name, row.get(4)?, row.get(5)?)?;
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
                })?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// All symbol nodes of the latest generation from `payload_nodes` without
    /// decoding `file_payloads.extraction_json`, ordered identically to
    /// `code_graph.rs` (`path`, `qualified_name`, `span_start`, `span_end`).
    ///
    /// Returns `Ok(None)` if `stop` returns `true` before completion.
    pub fn latest_graph_nodes_until(
        &self,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<Option<Vec<super::StoredGraphNode>>> {
        self.latest_graph_nodes_filtered_until(None, stop)
    }

    /// File-level nodes (`kind = 'File'`) of the latest generation from
    /// `payload_nodes`, ordered by `path`.
    pub fn latest_file_nodes_until(
        &self,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<Option<Vec<super::StoredGraphNode>>> {
        self.latest_graph_nodes_filtered_until(Some("File"), stop)
    }

    fn latest_graph_nodes_filtered_until(
        &self,
        kind_filter: Option<&str>,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<Option<Vec<super::StoredGraphNode>>> {
        if stop() {
            return Ok(None);
        }
        let conn = lock_conn(&self.conn)?;
        let Some(gen_id) = Self::latest_generation_id_locked(&conn)? else {
            return Ok(Some(Vec::new()));
        };
        let mut nodes = Vec::new();
        let sql = if kind_filter.is_some() {
            "SELECT n.qualified_name, n.name, p.path, n.kind, fp.language,
                    n.span_start, n.span_end, fp.content_hash, n.is_exported
               FROM file_rows r
               JOIN paths p ON p.id = r.file_id
               JOIN file_payloads fp ON fp.payload_id = r.payload_id
               JOIN payload_nodes n ON n.payload_id = r.payload_id
              WHERE r.valid_from <= ?1 AND (r.valid_to IS NULL OR ?1 < r.valid_to)
                AND n.kind = ?2
              ORDER BY p.path ASC, n.qualified_name ASC, n.span_start ASC, n.span_end ASC"
        } else {
            "SELECT n.qualified_name, n.name, p.path, n.kind, fp.language,
                    n.span_start, n.span_end, fp.content_hash, n.is_exported
               FROM file_rows r
               JOIN paths p ON p.id = r.file_id
               JOIN file_payloads fp ON fp.payload_id = r.payload_id
               JOIN payload_nodes n ON n.payload_id = r.payload_id
              WHERE r.valid_from <= ?1 AND (r.valid_to IS NULL OR ?1 < r.valid_to)
              ORDER BY p.path ASC, n.qualified_name ASC, n.span_start ASC, n.span_end ASC"
        };
        let mut stmt = conn.prepare(sql)?;
        let mut rows = match kind_filter {
            Some(kind) => stmt.query(params![gen_id, kind])?,
            None => stmt.query(params![gen_id])?,
        };
        let mut seen = 0usize;
        while let Some(row) = rows.next()? {
            seen += 1;
            if seen.is_multiple_of(256) && stop() {
                return Ok(None);
            }
            nodes.push(super::StoredGraphNode {
                id: row.get(0)?,
                name: row.get(1)?,
                path: row.get(2)?,
                kind: row.get(3)?,
                language: row.get(4)?,
                span_start: usize::try_from(row.get::<_, i64>(5)?.max(0)).unwrap_or(0),
                span_end: usize::try_from(row.get::<_, i64>(6)?.max(0)).unwrap_or(0),
                content_hash: row.get::<_, i64>(7)? as u64,
                is_exported: row.get::<_, i64>(8)? != 0,
            });
        }
        Ok(Some(nodes))
    }

    /// All route nodes of the latest generation from `payload_routes` without
    /// decoding `file_payloads.extraction_json`, ordered by `path`, `ord_in_file`.
    ///
    /// Returns `Ok(None)` if `stop` returns `true` before completion.
    pub fn latest_routes_until(
        &self,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<Option<Vec<super::StoredGraphRoute>>> {
        if stop() {
            return Ok(None);
        }
        let conn = lock_conn(&self.conn)?;
        let Some(gen_id) = Self::latest_generation_id_locked(&conn)? else {
            return Ok(Some(Vec::new()));
        };
        let mut stmt = conn.prepare(
            "SELECT pr.node_id, p.path, fp.language, fp.content_hash,
                    pr.path_pattern, pr.http_method, pr.framework,
                    pr.span_start, pr.span_end, pr.middleware_json
               FROM file_rows r
               JOIN paths p ON p.id = r.file_id
               JOIN file_payloads fp ON fp.payload_id = r.payload_id
               JOIN payload_routes pr ON pr.payload_id = r.payload_id
              WHERE r.valid_from <= ?1 AND (r.valid_to IS NULL OR ?1 < r.valid_to)
              ORDER BY p.path ASC, pr.ord_in_file ASC",
        )?;
        let mut rows = stmt.query(params![gen_id])?;
        let mut routes = Vec::new();
        let mut seen = 0usize;
        while let Some(row) = rows.next()? {
            seen += 1;
            if seen.is_multiple_of(256) && stop() {
                return Ok(None);
            }
            routes.push(super::StoredGraphRoute {
                node_id: row.get(0)?,
                path: row.get(1)?,
                language: row.get(2)?,
                content_hash: row.get::<_, i64>(3)? as u64,
                path_pattern: row.get(4)?,
                http_method: row.get(5)?,
                framework: row.get(6)?,
                span_start: usize::try_from(row.get::<_, i64>(7)?.max(0)).unwrap_or(0),
                span_end: usize::try_from(row.get::<_, i64>(8)?.max(0)).unwrap_or(0),
                middleware_json: row.get(9)?,
            });
        }
        Ok(Some(routes))
    }

    /// Execute a node-only Cypher query directly in SQLite without loading all
    /// graph nodes into Rust memory or joining `file_payloads`.
    ///
    /// Returns `Ok(Some((rows, total)))` in exact `code_graph.rs` order
    /// (`path ASC`, symbols by `(qualified_name, span_start, span_end)` before
    /// routes by `ord_in_file`, keeping the first row per duplicate `id`), or
    /// `Ok(None)` if cancelled via `stop`.
    pub fn cypher_query_nodes(
        &self,
        name_needle_ascii_lower: Option<&str>,
        limit: usize,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<Option<(Vec<super::CypherNodeRow>, usize)>> {
        if stop() {
            return Ok(None);
        }
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, _gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(Some((Vec::new(), 0)));
        };
        let has_routes = Self::relation_is_table(&snapshot, "payload_routes")?
            && snapshot.query_row(
                "SELECT EXISTS(
                    SELECT 1
                      FROM file_rows r
                      JOIN payload_routes pr ON pr.payload_id = r.payload_id
                     WHERE r.valid_to IS NULL
                 )",
                [],
                |row| row.get::<_, i64>(0).map(|v| v != 0),
            )?;
        if stop() {
            return Ok(None);
        }

        // 1. Exact deduplicated total count pushed into SQLite.
        let total: i64 = match (has_routes, name_needle_ascii_lower) {
            (false, None) => snapshot.query_row(
                "SELECT COUNT(DISTINCT n.qualified_name)
                   FROM file_rows r
                   JOIN payload_nodes n ON n.payload_id = r.payload_id
                  WHERE r.valid_to IS NULL",
                [],
                |row| row.get(0),
            )?,
            (false, Some(needle)) => snapshot.query_row(
                "SELECT COUNT(DISTINCT n.qualified_name)
                   FROM file_rows r
                   JOIN payload_nodes n ON n.payload_id = r.payload_id
                  WHERE r.valid_to IS NULL
                    AND INSTR(lower(n.name), ?1) > 0",
                params![needle],
                |row| row.get(0),
            )?,
            (true, None) => snapshot.query_row(
                "SELECT COUNT(DISTINCT id) FROM (
                    SELECT n.qualified_name AS id
                      FROM file_rows r
                      JOIN payload_nodes n ON n.payload_id = r.payload_id
                     WHERE r.valid_to IS NULL
                    UNION ALL
                    SELECT pr.node_id AS id
                      FROM file_rows r
                      JOIN payload_routes pr ON pr.payload_id = r.payload_id
                     WHERE r.valid_to IS NULL
                 )",
                [],
                |row| row.get(0),
            )?,
            (true, Some(needle)) => snapshot.query_row(
                "SELECT COUNT(DISTINCT id) FROM (
                    SELECT n.qualified_name AS id
                      FROM file_rows r
                      JOIN payload_nodes n ON n.payload_id = r.payload_id
                     WHERE r.valid_to IS NULL
                       AND INSTR(lower(n.name), ?1) > 0
                    UNION ALL
                    SELECT pr.node_id AS id
                      FROM file_rows r
                      JOIN payload_routes pr ON pr.payload_id = r.payload_id
                     WHERE r.valid_to IS NULL
                       AND INSTR(lower(pr.http_method || ' ' || pr.path_pattern), ?1) > 0
                 )",
                params![needle],
                |row| row.get(0),
            )?,
        };
        if stop() {
            return Ok(None);
        }
        if total <= 0 || limit == 0 {
            return Ok(Some((Vec::new(), total.max(0) as usize)));
        }

        // 2. Stream rows in exact `code_graph.rs` order, stopping as soon as
        // `limit` distinct node IDs are collected.
        let mut out = Vec::with_capacity(limit.min(total as usize));
        let mut seen: HashSet<String> = HashSet::with_capacity(limit.min(total as usize));
        let mut scanned = 0usize;

        let sql = match (has_routes, name_needle_ascii_lower.is_some()) {
            (false, false) => {
                "SELECT n.qualified_name, n.name, p.path, n.kind
                   FROM file_rows r
                   JOIN paths p ON p.id = r.file_id
                   JOIN payload_nodes n ON n.payload_id = r.payload_id
                  WHERE r.valid_to IS NULL
                  ORDER BY p.path ASC, n.qualified_name ASC, n.span_start ASC, n.span_end ASC"
            }
            (false, true) => {
                "SELECT n.qualified_name, n.name, p.path, n.kind
                   FROM file_rows r
                   JOIN paths p ON p.id = r.file_id
                   JOIN payload_nodes n ON n.payload_id = r.payload_id
                  WHERE r.valid_to IS NULL
                    AND INSTR(lower(n.name), ?1) > 0
                  ORDER BY p.path ASC, n.qualified_name ASC, n.span_start ASC, n.span_end ASC"
            }
            (true, false) => {
                "SELECT id, name, path, kind FROM (
                    SELECT p.path AS path, 0 AS is_route,
                           n.qualified_name AS k1, n.span_start AS k2, n.span_end AS k3,
                           n.qualified_name AS id, n.name AS name, n.kind AS kind
                      FROM file_rows r
                      JOIN paths p ON p.id = r.file_id
                      JOIN payload_nodes n ON n.payload_id = r.payload_id
                     WHERE r.valid_to IS NULL
                    UNION ALL
                    SELECT p.path AS path, 1 AS is_route,
                           '' AS k1, pr.ord_in_file AS k2, 0 AS k3,
                           pr.node_id AS id,
                           (pr.http_method || ' ' || pr.path_pattern) AS name,
                           'Route' AS kind
                      FROM file_rows r
                      JOIN paths p ON p.id = r.file_id
                      JOIN payload_routes pr ON pr.payload_id = r.payload_id
                     WHERE r.valid_to IS NULL
                 )
                 ORDER BY path ASC, is_route ASC, k1 ASC, k2 ASC, k3 ASC"
            }
            (true, true) => {
                "SELECT id, name, path, kind FROM (
                    SELECT p.path AS path, 0 AS is_route,
                           n.qualified_name AS k1, n.span_start AS k2, n.span_end AS k3,
                           n.qualified_name AS id, n.name AS name, n.kind AS kind
                      FROM file_rows r
                      JOIN paths p ON p.id = r.file_id
                      JOIN payload_nodes n ON n.payload_id = r.payload_id
                     WHERE r.valid_to IS NULL
                       AND INSTR(lower(n.name), ?1) > 0
                    UNION ALL
                    SELECT p.path AS path, 1 AS is_route,
                           '' AS k1, pr.ord_in_file AS k2, 0 AS k3,
                           pr.node_id AS id,
                           (pr.http_method || ' ' || pr.path_pattern) AS name,
                           'Route' AS kind
                      FROM file_rows r
                      JOIN paths p ON p.id = r.file_id
                      JOIN payload_routes pr ON pr.payload_id = r.payload_id
                     WHERE r.valid_to IS NULL
                       AND INSTR(lower(pr.http_method || ' ' || pr.path_pattern), ?1) > 0
                 )
                 ORDER BY path ASC, is_route ASC, k1 ASC, k2 ASC, k3 ASC"
            }
        };

        let mut stmt = snapshot.prepare(sql)?;
        let mut rows = if let Some(needle) = name_needle_ascii_lower {
            stmt.query(params![needle])?
        } else {
            stmt.query([])?
        };
        while let Some(row) = rows.next()? {
            scanned += 1;
            if scanned.is_multiple_of(256) && stop() {
                return Ok(None);
            }
            let id: String = row.get(0)?;
            if seen.insert(id.clone()) {
                out.push(super::CypherNodeRow {
                    id,
                    name: row.get(1)?,
                    path: row.get(2)?,
                    kind: row.get(3)?,
                });
                if out.len() >= limit {
                    break;
                }
            }
        }
        Ok(Some((out, total as usize)))
    }

    /// Look up one live node (`payload_nodes` or `payload_routes`) in exact
    /// `code_graph.rs` tie-break order, trying `file_id_hint` first.
    fn hydrate_cypher_node(
        snapshot: &Connection,
        has_routes: bool,
        file_id_hint: i64,
        node_id: &str,
    ) -> Result<Option<super::CypherNodeRow>> {
        // Fast path: check `file_id_hint` directly via unique `idx_file_rows_file`.
        let hinted: Option<(String, String, String)> = snapshot
            .query_row(
                "SELECT n.name, p.path, n.kind
                   FROM file_rows r
                   JOIN paths p ON p.id = r.file_id
                   JOIN payload_nodes n ON n.payload_id = r.payload_id
                  WHERE r.file_id = ?1
                    AND r.valid_to IS NULL
                    AND n.qualified_name = ?2
                  ORDER BY n.span_start ASC, n.span_end ASC
                  LIMIT 1",
                params![file_id_hint, node_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((name, path, kind)) = hinted {
            return Ok(Some(super::CypherNodeRow {
                id: node_id.to_string(),
                name,
                path,
                kind,
            }));
        }
        if has_routes {
            let hinted_route: Option<(String, String)> = snapshot
                .query_row(
                    "SELECT (pr.http_method || ' ' || pr.path_pattern), p.path
                       FROM file_rows r
                       JOIN paths p ON p.id = r.file_id
                       JOIN payload_routes pr ON pr.payload_id = r.payload_id
                      WHERE r.file_id = ?1
                        AND r.valid_to IS NULL
                        AND pr.node_id = ?2
                      ORDER BY pr.ord_in_file ASC
                      LIMIT 1",
                    params![file_id_hint, node_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((name, path)) = hinted_route {
                return Ok(Some(super::CypherNodeRow {
                    id: node_id.to_string(),
                    name,
                    path,
                    kind: "Route".to_string(),
                }));
            }
        }
        // Fallback: node lives in a different file than `file_id_hint`.
        let global_sym: Option<(String, String, String)> = snapshot
            .query_row(
                "SELECT n.name, p.path, n.kind
                   FROM file_rows r
                   JOIN paths p ON p.id = r.file_id
                   JOIN payload_nodes n ON n.payload_id = r.payload_id
                  WHERE r.valid_to IS NULL
                    AND n.qualified_name = ?1
                  ORDER BY p.path ASC, n.span_start ASC, n.span_end ASC
                  LIMIT 1",
                params![node_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if let Some((name, path, kind)) = global_sym {
            return Ok(Some(super::CypherNodeRow {
                id: node_id.to_string(),
                name,
                path,
                kind,
            }));
        }
        if has_routes {
            let global_route: Option<(String, String)> = snapshot
                .query_row(
                    "SELECT (pr.http_method || ' ' || pr.path_pattern), p.path
                       FROM file_rows r
                       JOIN paths p ON p.id = r.file_id
                       JOIN payload_routes pr ON pr.payload_id = r.payload_id
                      WHERE r.valid_to IS NULL
                        AND pr.node_id = ?1
                      ORDER BY p.path ASC, pr.ord_in_file ASC
                      LIMIT 1",
                    params![node_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            if let Some((name, path)) = global_route {
                return Ok(Some(super::CypherNodeRow {
                    id: node_id.to_string(),
                    name,
                    path,
                    kind: "Route".to_string(),
                }));
            }
        }
        Ok(None)
    }

    /// Execute an edge Cypher query with SQLite `edge_kind` and `b.path`
    /// pushdown, bounded top-K heap selection, exact deduplicated `total`,
    /// and point-lookup hydration of ONLY the `<= limit` returned rows.
    ///
    /// Never calls `latest_graph_nodes_until`, never joins `file_payloads`,
    /// and never sorts the full edge table in memory.
    pub fn cypher_query_edges<F>(
        &self,
        edge_kinds: &[&str],
        kind_label_of: F,
        name_needle_ascii_lower: Option<&str>,
        path_prefix: Option<&str>,
        limit: usize,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<Option<(Vec<super::CypherEdgeRow>, usize)>>
    where
        F: Fn(&str) -> &'static str,
    {
        if stop() {
            return Ok(None);
        }
        if edge_kinds.is_empty() {
            return Ok(Some((Vec::new(), 0)));
        }
        let conn = lock_conn(&self.conn)?;
        let Some((snapshot, gen)) = Self::latest_snapshot(&conn)? else {
            return Ok(Some((Vec::new(), 0)));
        };
        let has_routes = Self::relation_is_table(&snapshot, "payload_routes")?
            && snapshot.query_row(
                "SELECT EXISTS(
                    SELECT 1
                      FROM file_rows r
                      JOIN payload_routes pr ON pr.payload_id = r.payload_id
                     WHERE r.valid_to IS NULL
                 )",
                [],
                |row| row.get::<_, i64>(0).map(|v| v != 0),
            )?;
        if stop() {
            return Ok(None);
        }

        // Fast path for unfiltered edge queries (e.g. `MATCH (a)-[r:CALLS]->(b)
        // RETURN a, r, b LIMIT 10`): when the compact `generation_edge_snapshots`
        // blob is available and clean, scan interned `u32` symbol ranks directly
        // instead of full-scanning the 80+ MB `edge_rows` B-tree and building a
        // SQLite temp B-tree for `GROUP BY`. Live-endpoint filtering uses a compact
        // `Vec<bool>` bitset indexed by `GenerationEdges` symbol rank (zero String
        // allocations), and only the `<= limit` winning endpoints are hydrated via
        // indexed point lookups.
        if path_prefix.is_none() && name_needle_ascii_lower.is_none() {
            if let Some(edges) = self.latest_edge_snapshot_in_tx(&snapshot, gen)? {
                if stop() {
                    return Ok(None);
                }
                let mut distinct_labels: Vec<&'static str> =
                    edge_kinds.iter().map(|k| kind_label_of(k)).collect();
                distinct_labels.sort_unstable();
                distinct_labels.dedup();

                let kind_match: Vec<Option<u8>> = edges
                    .kind_labels()
                    .iter()
                    .map(|raw| {
                        let raw_str: &str = raw.as_ref();
                        if edge_kinds.contains(&raw_str) {
                            let lbl = kind_label_of(raw_str);
                            distinct_labels
                                .binary_search(&lbl)
                                .ok()
                                .and_then(|idx| u8::try_from(idx).ok())
                        } else {
                            None
                        }
                    })
                    .collect();

                if kind_match.iter().all(Option::is_none) {
                    return Ok(Some((Vec::new(), 0)));
                }

                let mut is_live = vec![false; edges.symbol_count()];
                {
                    let mut stmt = snapshot.prepare(
                        "SELECT n.qualified_name
                           FROM file_rows r
                           JOIN payload_nodes n ON n.payload_id = r.payload_id
                          WHERE r.valid_to IS NULL",
                    )?;
                    let mut rows = stmt.query([])?;
                    let mut n = 0usize;
                    while let Some(row) = rows.next()? {
                        n += 1;
                        if n.is_multiple_of(2048) && stop() {
                            return Ok(None);
                        }
                        let qname = row.get_ref(0)?.as_str()?;
                        if let Some(rank) = edges.symbol_rank(qname) {
                            is_live[rank as usize] = true;
                        }
                    }
                }
                if has_routes {
                    let mut rstmt = snapshot.prepare(
                        "SELECT pr.node_id
                           FROM file_rows r
                           JOIN payload_routes pr ON pr.payload_id = r.payload_id
                          WHERE r.valid_to IS NULL",
                    )?;
                    let mut rrows = rstmt.query([])?;
                    while let Some(row) = rrows.next()? {
                        let node_id = row.get_ref(0)?.as_str()?;
                        if let Some(rank) = edges.symbol_rank(node_id) {
                            is_live[rank as usize] = true;
                        }
                    }
                }

                // `(src_rank, tgt_rank, kind_ord, conf_ord)` is in exact
                // lexicographic order of `(source_symbol, target_symbol,
                // kind_label, conf_label)` because:
                // - `GenerationEdges` ranks symbols in byte order
                // - `distinct_labels` is sorted in byte order
                // - `"ambiguous"(0) < "extracted"(1) < "inferred"(2)`
                #[derive(Eq, PartialEq)]
                struct RankedWinner {
                    key: (u32, u32, u8, u8),
                    edge_id: u32,
                }
                impl Ord for RankedWinner {
                    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                        self.key.cmp(&other.key)
                    }
                }
                impl PartialOrd for RankedWinner {
                    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                        Some(self.cmp(other))
                    }
                }

                const CONF_LABELS: [&str; 3] = ["ambiguous", "extracted", "inferred"];
                let conf_ord_of = |id: u32| -> u8 {
                    let millis = devmap_extract::model::confidence_millis(edges.confidence(id));
                    if millis >= 800 {
                        1 // "extracted"
                    } else if millis >= 400 {
                        2 // "inferred"
                    } else {
                        0 // "ambiguous"
                    }
                };

                let mut seen: HashSet<(u32, u32, u8, u8)> = HashSet::new();
                let mut heap: std::collections::BinaryHeap<RankedWinner> =
                    std::collections::BinaryHeap::with_capacity(limit.saturating_add(1));
                let mut total = 0usize;

                for id in 0..edges.len() as u32 {
                    if (id as usize).is_multiple_of(4096) && stop() {
                        return Ok(None);
                    }
                    let Some(kind_ord) = kind_match[edges.kind_id(id) as usize] else {
                        continue;
                    };
                    let src_rank = edges.source_symbol_rank(id);
                    let tgt_rank = edges.target_symbol_rank(id);
                    if !is_live[src_rank as usize] || !is_live[tgt_rank as usize] {
                        continue;
                    }
                    let key = (src_rank, tgt_rank, kind_ord, conf_ord_of(id));
                    if !seen.insert(key) {
                        continue;
                    }
                    total += 1;
                    if limit > 0 {
                        let qualifies = heap.len() < limit
                            || heap.peek().is_some_and(|largest| key < largest.key);
                        if qualifies {
                            if heap.len() == limit {
                                heap.pop();
                            }
                            heap.push(RankedWinner { key, edge_id: id });
                        }
                    }
                }
                drop(seen);
                drop(is_live);

                let mut winners: Vec<RankedWinner> = heap.into_vec();
                winners.sort();

                // The edge that claimed a key in the scan above is whichever
                // came first out of the store, and edges sharing a key can
                // differ in evidence tier. Pick the smallest
                // `(resolution kind, source)` label pair per winning key, the
                // survivor `code_graph::graph_core` and the in-memory Cypher
                // path keep, so the row does not depend on edge order. Only
                // the `<= limit` winning keys are tracked.
                let mut evidence: HashMap<(u32, u32, u8, u8), (&'static str, &'static str)> =
                    winners
                        .iter()
                        .map(|winner| {
                            let res = edges.resolution(winner.edge_id);
                            (winner.key, (res.kind.label(), res.source.label()))
                        })
                        .collect();
                if !evidence.is_empty() {
                    for id in 0..edges.len() as u32 {
                        if (id as usize).is_multiple_of(4096) && stop() {
                            return Ok(None);
                        }
                        let Some(kind_ord) = kind_match[edges.kind_id(id) as usize] else {
                            continue;
                        };
                        let key = (
                            edges.source_symbol_rank(id),
                            edges.target_symbol_rank(id),
                            kind_ord,
                            conf_ord_of(id),
                        );
                        if let Some(smallest) = evidence.get_mut(&key) {
                            let res = edges.resolution(id);
                            let pair = (res.kind.label(), res.source.label());
                            if pair < *smallest {
                                *smallest = pair;
                            }
                        }
                    }
                }

                let mut hydrated_cache: HashMap<String, Option<super::CypherNodeRow>> =
                    HashMap::new();
                let mut path_id_stmt = snapshot.prepare("SELECT id FROM paths WHERE path = ?1")?;
                let mut out = Vec::with_capacity(winners.len());
                for winner in winners {
                    let src_sym = edges.source_symbol(winner.edge_id);
                    let tgt_sym = edges.target_symbol(winner.edge_id);
                    let src_file_id: i64 = path_id_stmt
                        .query_row(params![edges.source_file(winner.edge_id)], |r| r.get(0))
                        .optional()?
                        .unwrap_or(-1);
                    let tgt_file_id: i64 = path_id_stmt
                        .query_row(params![edges.target_file(winner.edge_id)], |r| r.get(0))
                        .optional()?
                        .unwrap_or(-1);
                    let a = if let Some(Some(cached)) = hydrated_cache.get(src_sym) {
                        cached.clone()
                    } else {
                        let Some(h) =
                            Self::hydrate_cypher_node(&snapshot, has_routes, src_file_id, src_sym)?
                        else {
                            continue;
                        };
                        hydrated_cache.insert(src_sym.to_string(), Some(h.clone()));
                        h
                    };
                    let b = if let Some(Some(cached)) = hydrated_cache.get(tgt_sym) {
                        cached.clone()
                    } else {
                        let Some(h) =
                            Self::hydrate_cypher_node(&snapshot, has_routes, tgt_file_id, tgt_sym)?
                        else {
                            continue;
                        };
                        hydrated_cache.insert(tgt_sym.to_string(), Some(h.clone()));
                        h
                    };
                    let res = edges.resolution(winner.edge_id);
                    let (resolution_kind, resolution_source) = evidence
                        .get(&winner.key)
                        .copied()
                        .unwrap_or((res.kind.label(), res.source.label()));
                    out.push(super::CypherEdgeRow {
                        a,
                        rel_edge_kind: edges.kind_label(winner.edge_id).to_string(),
                        b,
                        confidence: CONF_LABELS[winner.key.3 as usize],
                        resolution_kind,
                        resolution_source,
                    });
                }
                return Ok(Some((out, total)));
            }
        }

        // If `name_needle_ascii_lower` is provided, pre-collect only the live
        // node IDs whose `name` matches the needle (pushed into SQLite).
        let matching_src_ids: Option<HashSet<String>> =
            if let Some(needle) = name_needle_ascii_lower {
                let mut ids = HashSet::new();
                let mut stmt = snapshot.prepare(
                    "SELECT n.qualified_name
                   FROM file_rows r
                   JOIN payload_nodes n ON n.payload_id = r.payload_id
                  WHERE r.valid_to IS NULL
                    AND INSTR(lower(n.name), ?1) > 0",
                )?;
                let mut rows = stmt.query(params![needle])?;
                let mut n = 0usize;
                while let Some(row) = rows.next()? {
                    n += 1;
                    if n.is_multiple_of(512) && stop() {
                        return Ok(None);
                    }
                    ids.insert(row.get::<_, String>(0)?);
                }
                if has_routes {
                    let mut rstmt = snapshot.prepare(
                        "SELECT pr.node_id
                       FROM file_rows r
                       JOIN payload_routes pr ON pr.payload_id = r.payload_id
                      WHERE r.valid_to IS NULL
                        AND INSTR(lower(pr.http_method || ' ' || pr.path_pattern), ?1) > 0",
                    )?;
                    let mut rrows = rstmt.query(params![needle])?;
                    while let Some(row) = rrows.next()? {
                        ids.insert(row.get::<_, String>(0)?);
                    }
                }
                if ids.is_empty() {
                    return Ok(Some((Vec::new(), 0)));
                }
                Some(ids)
            } else {
                None
            };

        // For unfiltered queries (no `path_prefix` and no `name_filter`), load
        // only the lightweight live node ID set (no `file_payloads`, no
        // `paths`, no `ORDER BY`, no `name`/`kind`/`span` columns) so
        // dangling-edge checks are O(1) in RAM. When `path_prefix` or
        // `name_filter` is active, candidate edges are few, so we verify node
        // existence via a small memoized point-lookup cache instead of reading
        // all live node IDs.
        let use_live_id_set = path_prefix.is_none() && name_needle_ascii_lower.is_none();
        let live_ids: Option<HashSet<Box<str>>> = if use_live_id_set {
            let mut ids: HashSet<Box<str>> = HashSet::new();
            let mut stmt = snapshot.prepare(
                "SELECT n.qualified_name
                   FROM file_rows r
                   JOIN payload_nodes n ON n.payload_id = r.payload_id
                  WHERE r.valid_to IS NULL",
            )?;
            let mut rows = stmt.query([])?;
            let mut n = 0usize;
            while let Some(row) = rows.next()? {
                n += 1;
                if n.is_multiple_of(1024) && stop() {
                    return Ok(None);
                }
                ids.insert(row.get_ref(0)?.as_str()?.into());
            }
            if has_routes {
                let mut rstmt = snapshot.prepare(
                    "SELECT pr.node_id
                       FROM file_rows r
                       JOIN payload_routes pr ON pr.payload_id = r.payload_id
                      WHERE r.valid_to IS NULL",
                )?;
                let mut rrows = rstmt.query([])?;
                while let Some(row) = rrows.next()? {
                    ids.insert(row.get_ref(0)?.as_str()?.into());
                }
            }
            Some(ids)
        } else {
            None
        };

        // Build SQLite query pushing `edge_kind IN (...)`, `path_prefix`
        // (via `paths` index + `idx_edge_rows_target`), and `GROUP BY`
        // deduplication on `(source_symbol, target_symbol, kind_label, conf)`
        // directly into SQLite so Rust allocates zero per-row Strings.
        //
        // The last column is the group's evidence: the smallest
        // `(resolution kind, source)` label pair, the survivor
        // `code_graph::graph_core` keeps when edges sharing an identity differ
        // in tier. The pair is joined by a space, which sorts below every
        // label byte, so `MIN` over the joined text is `MIN` over the pair. A
        // row without the column gets the labelled reconstruction
        // `edge_index::reconstructed_resolution` gives it.
        let mut bind_params: Vec<Box<dyn ToSql>> = Vec::new();
        let mut sql = String::from(
            "SELECT e.source_symbol, e.target_symbol, MIN(e.edge_kind),
                    CASE WHEN CAST(ROUND(e.confidence * 1000.0) AS INTEGER) >= 800 THEN 'extracted'
                         WHEN CAST(ROUND(e.confidence * 1000.0) AS INTEGER) >= 400 THEN 'inferred'
                         ELSE 'ambiguous' END AS conf,
                    MIN(e.source_file_id), MIN(e.target_file_id),
                    MIN(CASE WHEN e.resolution IS NOT NULL THEN e.resolution || ' stored'
                             WHEN e.source_file_id = e.target_file_id THEN 'SameFile reconstructed'
                             ELSE 'UniqueGlobal reconstructed' END)",
        );
        if edge_kinds.len() > 1 {
            sql.push_str(", CASE e.edge_kind");
            for &kind in edge_kinds {
                sql.push_str(" WHEN ? THEN ?");
                bind_params.push(Box::new(kind.to_string()));
                bind_params.push(Box::new(kind_label_of(kind).to_string()));
            }
            sql.push_str(" ELSE e.edge_kind END AS kind_grp");
        }
        sql.push_str(" FROM edge_rows e");
        if path_prefix.is_some() {
            sql.push_str(" JOIN paths tp ON tp.id = e.target_file_id");
        }
        sql.push_str(" WHERE e.valid_to IS NULL AND e.edge_kind IN (");
        for (idx, kind) in edge_kinds.iter().enumerate() {
            if idx > 0 {
                sql.push_str(", ");
            }
            sql.push('?');
            bind_params.push(Box::new((*kind).to_string()));
        }
        sql.push(')');

        if let Some(prefix) = path_prefix {
            if !prefix.is_empty() {
                if let Some(upper) = ascii_prefix_upper_bound(prefix) {
                    sql.push_str(" AND tp.path >= ? AND tp.path < ?");
                    bind_params.push(Box::new(prefix.to_string()));
                    bind_params.push(Box::new(upper));
                } else {
                    sql.push_str(" AND SUBSTR(tp.path, 1, length(?)) = ?");
                    bind_params.push(Box::new(prefix.to_string()));
                    bind_params.push(Box::new(prefix.to_string()));
                }
            }
        }
        if edge_kinds.len() > 1 {
            sql.push_str(" GROUP BY e.source_symbol, e.target_symbol, kind_grp, conf");
        } else {
            sql.push_str(" GROUP BY e.source_symbol, e.target_symbol, conf");
        }

        // Bounded max-heap of size `<= limit` keyed by
        // `(source_symbol, target_symbol, kind_label, conf_label)` so we keep
        // the `limit` lexicographically smallest distinct edges without sorting
        // the full edge table or allocating Strings for non-winning rows.
        #[derive(Eq, PartialEq)]
        struct TopEdge {
            source: String,
            target: String,
            kind_label: &'static str,
            conf_label: &'static str,
            raw_edge_kind: String,
            source_file_id: i64,
            target_file_id: i64,
            evidence: String,
        }
        impl Ord for TopEdge {
            fn cmp(&self, other: &Self) -> std::cmp::Ordering {
                (
                    self.source.as_str(),
                    self.target.as_str(),
                    self.kind_label,
                    self.conf_label,
                )
                    .cmp(&(
                        other.source.as_str(),
                        other.target.as_str(),
                        other.kind_label,
                        other.conf_label,
                    ))
            }
        }
        impl PartialOrd for TopEdge {
            fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
                Some(self.cmp(other))
            }
        }

        let mut heap: std::collections::BinaryHeap<TopEdge> =
            std::collections::BinaryHeap::with_capacity(limit.saturating_add(1));
        let mut hydrated_cache: HashMap<String, Option<super::CypherNodeRow>> = HashMap::new();
        let mut total = 0usize;
        let mut scanned = 0usize;

        let mut stmt = snapshot.prepare(&sql)?;
        let param_refs: Vec<&dyn ToSql> = bind_params.iter().map(|b| b.as_ref()).collect();
        let mut rows = stmt.query(params_from_iter(param_refs))?;
        while let Some(row) = rows.next()? {
            scanned += 1;
            if scanned.is_multiple_of(1024) && stop() {
                return Ok(None);
            }
            let source = row.get_ref(0)?.as_str()?;
            if let Some(ref allowed_src) = matching_src_ids {
                if !allowed_src.contains(source) {
                    continue;
                }
            }
            let target = row.get_ref(1)?.as_str()?;
            let raw_edge_kind = row.get_ref(2)?.as_str()?;
            let conf_str = row.get_ref(3)?.as_str()?;
            let source_file_id: i64 = row.get(4)?;
            let target_file_id: i64 = row.get(5)?;
            let evidence = row.get_ref(6)?.as_str()?;

            let kind_label = kind_label_of(raw_edge_kind);
            let conf_label: &'static str = match conf_str {
                "extracted" => "extracted",
                "inferred" => "inferred",
                _ => "ambiguous",
            };

            if let Some(ref ids) = live_ids {
                if !ids.contains(source) || !ids.contains(target) {
                    continue;
                }
            } else {
                // Verify both endpoints exist in live nodes (and that `b.path`
                // matches `path_prefix` on the hydrated node in case `target`
                // lives in a different file than `target_file_id`).
                let src_exists = if let Some(cached) = hydrated_cache.get(source) {
                    cached.is_some()
                } else {
                    let h =
                        Self::hydrate_cypher_node(&snapshot, has_routes, source_file_id, source)?;
                    let ok = h.is_some();
                    hydrated_cache.insert(source.to_string(), h);
                    ok
                };
                if !src_exists {
                    continue;
                }
                let tgt_ok = if let Some(cached) = hydrated_cache.get(target) {
                    cached
                        .as_ref()
                        .is_some_and(|b| path_prefix.is_none_or(|p| b.path.starts_with(p)))
                } else {
                    let h =
                        Self::hydrate_cypher_node(&snapshot, has_routes, target_file_id, target)?;
                    let ok = h
                        .as_ref()
                        .is_some_and(|b| path_prefix.is_none_or(|p| b.path.starts_with(p)));
                    hydrated_cache.insert(target.to_string(), h);
                    ok
                };
                if !tgt_ok {
                    continue;
                }
            }

            total += 1;

            if limit > 0 {
                let qualifies = if heap.len() < limit {
                    true
                } else if let Some(largest) = heap.peek() {
                    (source, target, kind_label, conf_label)
                        < (
                            largest.source.as_str(),
                            largest.target.as_str(),
                            largest.kind_label,
                            largest.conf_label,
                        )
                } else {
                    false
                };
                if qualifies {
                    if heap.len() == limit {
                        heap.pop();
                    }
                    heap.push(TopEdge {
                        source: source.to_string(),
                        target: target.to_string(),
                        kind_label,
                        conf_label,
                        raw_edge_kind: raw_edge_kind.to_string(),
                        source_file_id,
                        target_file_id,
                        evidence: evidence.to_string(),
                    });
                }
            }
        }
        drop(rows);
        drop(stmt);
        drop(live_ids);

        // Drain the `<= limit` winning edges in ascending order and hydrate
        // ONLY those rows via indexed point lookups.
        let mut winners: Vec<TopEdge> = heap.into_vec();
        winners.sort();

        let mut out = Vec::with_capacity(winners.len());
        for edge in winners {
            let a = if let Some(Some(cached)) = hydrated_cache.get(&edge.source) {
                cached.clone()
            } else {
                let Some(h) = Self::hydrate_cypher_node(
                    &snapshot,
                    has_routes,
                    edge.source_file_id,
                    &edge.source,
                )?
                else {
                    continue;
                };
                hydrated_cache.insert(edge.source.clone(), Some(h.clone()));
                h
            };
            let b = if let Some(Some(cached)) = hydrated_cache.get(&edge.target) {
                cached.clone()
            } else {
                let Some(h) = Self::hydrate_cypher_node(
                    &snapshot,
                    has_routes,
                    edge.target_file_id,
                    &edge.target,
                )?
                else {
                    continue;
                };
                hydrated_cache.insert(edge.target.clone(), Some(h.clone()));
                h
            };
            // An unknown stored tier is refused, never rounded to a
            // neighbour: the same rule `generation_edges` reads rows under.
            let (stored_kind, stored_source) = edge
                .evidence
                .split_once(' ')
                .unwrap_or((edge.evidence.as_str(), ""));
            let resolution_kind = crate::edge_index::resolution_kind_from_stored(stored_kind)
                .map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        6,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?
                .label();
            let resolution_source = if stored_source == "stored" {
                crate::edge_index::ResolutionSource::Stored
            } else {
                crate::edge_index::ResolutionSource::Reconstructed
            }
            .label();
            out.push(super::CypherEdgeRow {
                a,
                rel_edge_kind: edge.raw_edge_kind,
                b,
                confidence: edge.conf_label,
                resolution_kind,
                resolution_source,
            });
        }

        Ok(Some((out, total)))
    }

    /// Sorted list of all indexed file paths in the latest generation.
    pub fn latest_indexed_file_paths(&self) -> Result<Vec<String>> {
        let conn = lock_conn(&self.conn)?;
        let Some(gen_id) = Self::latest_generation_id_locked(&conn)? else {
            return Ok(Vec::new());
        };
        let mut stmt = conn.prepare(
            "SELECT DISTINCT p.path
               FROM file_rows r
               JOIN paths p ON p.id = r.file_id
              WHERE r.valid_from <= ?1 AND (r.valid_to IS NULL OR ?1 < r.valid_to)
              ORDER BY p.path ASC",
        )?;
        let rows = stmt.query_map(params![gen_id], |row| row.get::<_, String>(0))?;
        rows.collect()
    }

    /// Indexed HTTP client call sites for the latest generation from
    /// `payload_route_sites`, ordered by `path ASC, ord_in_file ASC`.
    ///
    /// Returns `Ok(None)` when `stop` triggers, when the store predates v40
    /// (`payload_route_sites` or `file_payloads.route_sites_bytes` absent), or
    /// when any live file payload in the latest generation has
    /// `route_sites_bytes IS NULL` (e.g. a store migrated from v39 that has not
    /// been rebuilt yet), signaling the caller to fall back to disk scanning.
    pub fn latest_route_sites_until(
        &self,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<Option<super::StoredRouteSiteScan>> {
        if stop() {
            return Ok(None);
        }
        let conn = lock_conn(&self.conn)?;
        if !Self::relation_is_table(&conn, "payload_route_sites")?
            || !Self::has_column(&conn, "file_payloads", "route_sites_bytes")?
        {
            return Ok(None);
        }
        let Some(gen_id) = Self::latest_generation_id_locked(&conn)? else {
            return Ok(Some(super::StoredRouteSiteScan::default()));
        };
        let (files_eligible, unindexed, source_bytes_read): (i64, i64, i64) = conn.query_row(
            "SELECT COUNT(*),
                    COALESCE(SUM(CASE WHEN fp.route_sites_bytes IS NULL THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(fp.route_sites_bytes), 0)
               FROM file_rows r
               JOIN file_payloads fp ON fp.payload_id = r.payload_id
              WHERE r.valid_from <= ?1 AND (r.valid_to IS NULL OR ?1 < r.valid_to)",
            params![gen_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        if unindexed > 0 {
            return Ok(None);
        }
        let mut stmt = conn.prepare(&format!(
            "SELECT p.path, {}
               FROM file_rows r
               JOIN paths p ON p.id = r.file_id
               JOIN payload_route_sites prs ON prs.payload_id = r.payload_id
              WHERE r.valid_from <= ?1 AND (r.valid_to IS NULL OR ?1 < r.valid_to)
              ORDER BY p.path ASC, prs.ord_in_file ASC",
            crate::route_site_rows::COLUMNS
        ))?;
        let mut rows_iter = stmt.query(params![gen_id])?;
        let mut rows = Vec::new();
        let mut seen = 0usize;
        while let Some(row) = rows_iter.next()? {
            seen += 1;
            if seen.is_multiple_of(256) && stop() {
                return Ok(None);
            }
            // A row written before sites followed today's rule, and not yet
            // rewritten, answers as a fresh one does.
            let path: String = row.get(0)?;
            let mut site = crate::route_site_rows::site_of(row, 1)?;
            devmap_extract::route_sites::withhold_site(&path, &mut site);
            rows.push(super::StoredRouteSite {
                path,
                line: site.line,
                url: site.url,
                verb: site.verb,
                response_var: site.response_var,
                keys_json: serde_json::Value::from(site.accessed_keys).to_string(),
                unreadable_count: site.unreadable_count,
            });
        }
        Ok(Some(super::StoredRouteSiteScan {
            files_eligible: usize::try_from(files_eligible.max(0)).unwrap_or(0),
            source_bytes_read: u64::try_from(source_bytes_read.max(0)).unwrap_or(0),
            rows,
        }))
    }

    /// Resolve only the symbols whose `qualified_name` is in `ids` or whose
    /// bare `name` is in `names` in the latest generation, ordered identically
    /// to `code_graph.rs` (`path`, `qualified_name`, `span_start`, `span_end`).
    pub fn latest_symbols_by_ids_or_names_until(
        &self,
        ids: &std::collections::BTreeSet<String>,
        names: &std::collections::BTreeSet<String>,
        stop: &mut dyn FnMut() -> bool,
    ) -> Result<Option<Vec<super::StoredGraphNode>>> {
        if ids.is_empty() && names.is_empty() {
            return Ok(Some(Vec::new()));
        }
        if stop() {
            return Ok(None);
        }
        let conn = lock_conn(&self.conn)?;
        let Some(gen_id) = Self::latest_generation_id_locked(&conn)? else {
            return Ok(Some(Vec::new()));
        };
        // Stream `payload_nodes` in SQLite and materialize only matching rows
        // (avoids hitting SQLite's variable limit while keeping memory bounded
        // to the handful of referenced handler/middleware symbols).
        let mut stmt = conn.prepare(
            "SELECT n.qualified_name, n.name, p.path, n.kind, fp.language,
                    n.span_start, n.span_end, fp.content_hash, n.is_exported
               FROM file_rows r
               JOIN paths p ON p.id = r.file_id
               JOIN file_payloads fp ON fp.payload_id = r.payload_id
               JOIN payload_nodes n ON n.payload_id = r.payload_id
              WHERE r.valid_from <= ?1 AND (r.valid_to IS NULL OR ?1 < r.valid_to)
              ORDER BY p.path ASC, n.qualified_name ASC, n.span_start ASC, n.span_end ASC",
        )?;
        let mut rows = stmt.query(params![gen_id])?;
        let mut matched = Vec::new();
        let mut seen = 0usize;
        while let Some(row) = rows.next()? {
            seen += 1;
            if seen.is_multiple_of(512) && stop() {
                return Ok(None);
            }
            let qname = row.get_ref(0)?.as_str()?;
            let name = row.get_ref(1)?.as_str()?;
            if !ids.contains(qname) && !names.contains(name) {
                continue;
            }
            matched.push(super::StoredGraphNode {
                id: qname.to_string(),
                name: name.to_string(),
                path: row.get(2)?,
                kind: row.get(3)?,
                language: row.get(4)?,
                span_start: usize::try_from(row.get::<_, i64>(5)?.max(0)).unwrap_or(0),
                span_end: usize::try_from(row.get::<_, i64>(6)?.max(0)).unwrap_or(0),
                content_hash: row.get::<_, i64>(7)? as u64,
                is_exported: row.get::<_, i64>(8)? != 0,
            });
        }
        Ok(Some(matched))
    }

    /// Stream lightweight per-file metadata (`path`, `language`, `parse_outcome`,
    /// `engine`, `wiring`) for the latest generation one row at a time,
    /// decoding only the `wiring` field from `extraction_json` and dropping
    /// each payload immediately so peak memory stays bounded.
    ///
    /// Returns `Ok(false)` if `stop` returned `true` before completion.
    pub fn for_each_latest_file_wiring_until<F>(
        &self,
        stop: &mut dyn FnMut() -> bool,
        mut cb: F,
    ) -> Result<bool>
    where
        F: FnMut(
            &str,
            &str,
            &devmap_extract::model::ParseOutcome,
            &devmap_extract::model::ExtractionEngine,
            &[devmap_extract::model::WiringAnnotation],
        ),
    {
        #[derive(serde::Deserialize)]
        struct WiringOnly {
            #[serde(default)]
            wiring: Vec<devmap_extract::model::WiringAnnotation>,
        }

        if stop() {
            return Ok(false);
        }
        let conn = lock_conn(&self.conn)?;
        let Some(gen_id) = Self::latest_generation_id_locked(&conn)? else {
            return Ok(true);
        };
        let mut stmt = conn.prepare(
            "SELECT p.path, fp.language, fp.parse_outcome_json, fp.engine_json, fp.extraction_json
               FROM file_rows r
               JOIN paths p ON p.id = r.file_id
               JOIN file_payloads fp ON fp.payload_id = r.payload_id
              WHERE r.valid_from <= ?1 AND (r.valid_to IS NULL OR ?1 < r.valid_to)
              ORDER BY p.path ASC",
        )?;
        let mut rows = stmt.query(params![gen_id])?;
        while let Some(row) = rows.next()? {
            if stop() {
                return Ok(false);
            }
            let path: String = row.get(0)?;
            let language: String = row.get(1)?;
            let parse_outcome_json: String = row.get(2)?;
            let engine_json: String = row.get(3)?;
            let doc = crate::payload_codec::decode_value(row.get_ref(4)?, &path)?;
            let parse_outcome: devmap_extract::model::ParseOutcome =
                serde_json::from_str(&parse_outcome_json).map_err(|error| {
                    refusal(format!(
                        "stored parse_outcome_json for {path} is invalid JSON: {error}"
                    ))
                })?;
            let engine: devmap_extract::model::ExtractionEngine =
                serde_json::from_str(&engine_json).map_err(|error| {
                    refusal(format!(
                        "stored engine_json for {path} is invalid JSON: {error}"
                    ))
                })?;
            let wiring_only: WiringOnly = serde_json::from_str(doc.as_ref()).map_err(|error| {
                refusal(format!(
                    "stored extraction for {path} is invalid JSON: {error}"
                ))
            })?;
            cb(
                &path,
                &language,
                &parse_outcome,
                &engine,
                &wiring_only.wiring,
            );
        }
        Ok(true)
    }
}

/// The evidence columns of one dead row, starting at `first` (sites, path, byte).
///
/// `NULL` sites is "no evidence recorded" — an exempt or confident row, or a
/// generation written before v27 — which is not the same fact as zero sites.
fn dead_evidence_from(
    row: &rusqlite::Row<'_>,
    first: usize,
) -> rusqlite::Result<Option<DeadEvidence>> {
    let Some(sites) = row.get::<_, Option<i64>>(first)? else {
        return Ok(None);
    };
    Ok(Some(DeadEvidence {
        sites: u32::try_from(sites).unwrap_or(u32::MAX),
        first_path: row.get(first + 1)?,
        first_byte: row
            .get::<_, Option<i64>>(first + 2)?
            .and_then(|byte| u32::try_from(byte).ok()),
        first_line: None,
    }))
}

#[cfg(all(test, feature = "parse"))]
mod docstrings_tests {
    use super::*;
    use devmap_extract::extract_file;
    use devmap_resolve::Resolver;

    type FileFixture<'a> = (&'a str, &'a str, &'a [(&'a str, &'a str)]);

    fn save_files(store: &Store, files: &[FileFixture<'_>]) {
        let extractions: Vec<Extraction> = files
            .iter()
            .map(|(path, src, docs)| {
                let mut ext = extract_file(path, src);
                for symbol in &mut ext.symbols {
                    if let Some((_, doc)) = docs.iter().find(|(name, _)| *name == symbol.name) {
                        symbol.docstring = Some((*doc).to_string());
                    }
                }
                ext
            })
            .collect();
        let mut resolver = Resolver::new();
        resolver.index_extractions(&extractions);
        let resolution = resolver.resolve_all(&extractions).unwrap();
        let analysis = devmap_analyze::analyze(&extractions, &resolution);
        store
            .save_generation(&extractions, &resolution, &analysis)
            .unwrap();
    }

    #[test]
    fn latest_docstrings_until_streams_caches_and_evicts_on_commit() {
        let store = Store::open_in_memory().unwrap();

        // Empty store returns an empty map (not None, which means cancelled).
        let empty = store
            .latest_docstrings_until(&mut || false)
            .unwrap()
            .expect("empty store must return Some(empty)");
        assert!(empty.is_empty());

        save_files(
            &store,
            &[
                (
                    "a.py",
                    "def alpha():\n    return 1\n\ndef blank():\n    return 2\n",
                    &[("alpha", "  Alpha doc.  "), ("blank", "   ")],
                ),
                (
                    "b.py",
                    "def beta():\n    return 3\n",
                    &[("beta", "Beta doc.")],
                ),
            ],
        );

        let first = store
            .latest_docstrings_until(&mut || false)
            .unwrap()
            .expect("gen 1 docstrings");
        assert_eq!(
            first.get("a.py::alpha").map(String::as_str),
            Some("Alpha doc.")
        );
        assert_eq!(
            first.get("b.py::beta").map(String::as_str),
            Some("Beta doc.")
        );
        assert!(
            !first.contains_key("a.py::blank"),
            "whitespace-only docstrings must be excluded"
        );

        // Second call on the same generation hits the cache and returns the same Arc.
        let second = store
            .latest_docstrings_until(&mut || false)
            .unwrap()
            .expect("cached gen 1 docstrings");
        assert!(
            std::sync::Arc::ptr_eq(&first, &second),
            "second call on the same generation must reuse cached Arc"
        );

        // Corrupting file_payloads in-place while the generation id is unchanged
        // proves the warm call performed zero file_payloads reads.
        {
            let conn = lock_conn(&store.conn).unwrap();
            conn.execute("UPDATE file_payloads SET extraction_json = 'not-json'", [])
                .unwrap();
        }
        let third = store
            .latest_docstrings_until(&mut || false)
            .unwrap()
            .expect("warm call must hit cache without reading file_payloads");
        assert!(std::sync::Arc::ptr_eq(&first, &third));

        // Committing a new generation evicts the previous cache entry.
        save_files(
            &store,
            &[(
                "a.py",
                "def alpha():\n    return 1\n",
                &[("alpha", "Updated alpha doc.")],
            )],
        );
        let gen2 = store
            .latest_docstrings_until(&mut || false)
            .unwrap()
            .expect("gen 2 docstrings");
        assert!(!std::sync::Arc::ptr_eq(&first, &gen2));
        assert_eq!(
            gen2.get("a.py::alpha").map(String::as_str),
            Some("Updated alpha doc.")
        );
        assert!(!gen2.contains_key("b.py::beta"));
    }

    #[test]
    fn latest_docstrings_until_respects_cancellation_between_rows() {
        let store = Store::open_in_memory().unwrap();
        save_files(
            &store,
            &[
                ("a.py", "def a():\n    return 1\n", &[("a", "Doc A.")]),
                ("b.py", "def b():\n    return 2\n", &[("b", "Doc B.")]),
                ("c.py", "def c():\n    return 3\n", &[("c", "Doc C.")]),
            ],
        );

        // Cancel on the second row check (after 1st call up-front + 1st row).
        let mut checks = 0usize;
        let cancelled = store
            .latest_docstrings_until(&mut || {
                checks += 1;
                checks >= 3
            })
            .unwrap();
        assert!(cancelled.is_none(), "cancelled call must return None");

        // Partial results must not have been cached; an uncancelled call returns all 3.
        let full = store
            .latest_docstrings_until(&mut || false)
            .unwrap()
            .expect("uncancelled call after cancellation must succeed");
        assert_eq!(full.len(), 3);
        assert_eq!(full.get("c.py::c").map(String::as_str), Some("Doc C."));
    }
}

fn path_under_prefix(path: &str, prefix: &str) -> bool {
    path == prefix
        || (path.len() > prefix.len()
            && path.starts_with(prefix)
            && path.as_bytes()[prefix.len()] == b'/')
}

fn append_dead_paths(sql: &mut String, params: &mut Vec<Box<dyn ToSql>>, paths: &[String]) {
    if paths.is_empty() {
        return;
    }
    sql.push_str(" AND (");
    for (index, path) in paths.iter().enumerate() {
        if index > 0 {
            sql.push_str(" OR ");
        }
        sql.push_str("(d.file_path = ? OR substr(d.file_path, 1, length(?) + 1) = (? || '/'))");
        params.push(Box::new(path.clone()));
        params.push(Box::new(path.clone()));
        params.push(Box::new(path.clone()));
    }
    sql.push(')');
}

fn append_dead_filter_clauses(
    sql: &mut String,
    params: &mut Vec<Box<dyn ToSql>>,
    filter: Option<&DeadFilter>,
    is_exempt: bool,
) {
    let need_paths_join = filter.is_some_and(|f| !f.languages.is_empty() || !f.kinds.is_empty());
    let need_files_join = filter.is_some_and(|f| !f.languages.is_empty());
    if need_paths_join {
        sql.push_str(" JOIN paths p ON p.path = d.file_path");
    }
    if need_files_join {
        sql.push_str(
            " JOIN generation_files f
               ON f.generation_id = d.generation_id AND f.file_id = p.id",
        );
    }
    sql.push_str(if is_exempt {
        " WHERE d.generation_id = ? AND d.is_exempt = 1"
    } else {
        " WHERE d.generation_id = ? AND d.is_exempt = 0"
    });
    let Some(f) = filter else {
        return;
    };
    append_dead_paths(sql, params, &f.paths);
    append_languages(sql, params, &f.languages);
    if !f.kinds.is_empty() {
        sql.push_str(
            " AND EXISTS (
                  SELECT 1
                    FROM generation_nodes n
                   WHERE n.generation_id = d.generation_id
                     AND n.file_id = p.id
                     AND (n.qualified_name = (d.file_path || '::' || d.symbol_name)
                          OR n.qualified_name = d.symbol_name
                          OR n.name = d.symbol_name)
                     AND n.kind IN (",
        );
        for (index, kind) in f.kinds.iter().enumerate() {
            if index > 0 {
                sql.push_str(", ");
            }
            sql.push('?');
            params.push(Box::new(kind.clone()));
        }
        sql.push_str("))");
    }
    if f.min_confidence > 0.0 {
        sql.push_str(" AND ROUND(d.confidence * 1000) >= ?");
        params.push(Box::new(confidence_millis(f.min_confidence)));
    }
}

fn decode_sketch(
    blob: Option<Vec<u8>>,
) -> Option<[u32; devmap_extract::model::SHINGLE_SKETCH_LEN]> {
    let bytes = blob?;
    let expected = devmap_extract::model::SHINGLE_SKETCH_LEN * 4;
    if bytes.len() != expected {
        return None;
    }
    let mut out = [0u32; devmap_extract::model::SHINGLE_SKETCH_LEN];
    for (slot, chunk) in out.iter_mut().zip(bytes.as_chunks::<4>().0) {
        *slot = u32::from_le_bytes(*chunk);
    }
    Some(out)
}

/// Compute an exclusive UTF-8 upper bound for a `starts_with(prefix)` B-tree
/// range scan (`path >= prefix AND path < upper`) when `prefix` is non-empty
/// ASCII with a last byte strictly less than `0x7F`.
fn ascii_prefix_upper_bound(prefix: &str) -> Option<String> {
    if prefix.is_empty() || !prefix.is_ascii() {
        return None;
    }
    let mut bytes = prefix.as_bytes().to_vec();
    let last = bytes.last_mut()?;
    if *last >= 0x7F {
        return None;
    }
    *last += 1;
    String::from_utf8(bytes).ok()
}
